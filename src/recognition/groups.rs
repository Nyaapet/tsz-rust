//! One billable plan for a small family, then separate decisions for each sense.
//! No group output authorizes an individual question.
use super::{material::Term, suggestions::Profile, *};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

const GROUP_SIZE: usize = 8;
const MAX_TERMS: usize = 44;

fn topic(pos: &str, raw: &str) -> String {
    match pos {
        "preposition" => "介词搭配",
        "conjunction" => "分句逻辑",
        "pronoun" => "指代与句法位置",
        "determiner" => "名词限定与数",
        "interjection" => "应答意图",
        "numeral" => "数词与量词",
        _ if raw.trim().is_empty() => "其他",
        _ => raw,
    }
    .to_owned()
}

pub(super) async fn partition(tx: &mut Tx<'_>, batch: Uuid) -> Result<(), AppError> {
    let rows: Vec<(Uuid, String, String, String, String, DbJson<Profile>)> = sqlx::query_as(
        "SELECT i.id,s.level,s.pos,s.word,s.material->>'british_word',i.profile
       FROM recognition.items i JOIN recognition.current_sources s ON s.id=i.source_id
       JOIN recognition.batches b ON b.id=i.batch_id
       WHERE i.batch_id=$1 AND i.status='queued' AND s.unchanged AND b.gap_only
         AND i.profile->>'short_definition'<>'' AND i.profile->'anchor' IS NULL
       ORDER BY s.meaning_id",
    )
    .bind(batch)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut buckets = BTreeMap::new();
    for (id, level, pos, us, gb, p) in rows {
        let key = (level, topic(&pos, &p.topic), pos);
        buckets.entry(key).or_insert_with(Vec::new).push((
            id,
            [us.to_lowercase(), gb.to_lowercase()],
            p.neighbors
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<HashSet<_>>(),
        ));
    }
    for ((level, domain, pos), mut rows) in buckets {
        // Prefer mutual neighbors in a bucket, and avoid a tail of one.
        while rows.len() >= 2 {
            let size = rows.len().div_ceil(rows.len().div_ceil(GROUP_SIZE));
            let mut family = vec![rows.remove(0)];
            while family.len() < size {
                let best = rows
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, (_, words, hints))| {
                        family
                            .iter()
                            .map(|(_, other_words, other_hints)| {
                                let linked = words.iter().any(|w| other_hints.contains(w)) as usize
                                    + other_words.iter().any(|w| hints.contains(w)) as usize;
                                linked * 10 + hints.intersection(other_hints).count()
                            })
                            .sum::<usize>()
                    })
                    .map(|(i, _)| i)
                    .expect("family size bounded by remaining rows");
                family.push(rows.remove(best));
            }
            let ids: Vec<_> = family.into_iter().map(|m| m.0).collect();
            let gid = Uuid::now_v7();
            sqlx::query("INSERT INTO recognition.semantic_groups(id,batch_id,level,pos,topic) VALUES($1,$2,$3,$4,$5)")
              .bind(gid).bind(batch).bind(&level).bind(&pos).bind(&domain)
              .execute(&mut **tx).await.map_err(AppError::internal)?;
            sqlx::query("UPDATE recognition.items SET semantic_group_id=$1 WHERE batch_id=$2 AND id=ANY($3)")
              .bind(gid).bind(batch).bind(ids).execute(&mut **tx).await.map_err(AppError::internal)?;
        }
    }
    Ok(())
}
pub(super) enum Claim {
    Done,
    Waiting,
    Run(Uuid, Uuid),
}
pub(super) async fn claim(tx: &mut Tx<'_>, batch: Uuid) -> Result<Claim, AppError> {
    let token = Uuid::now_v7();
    let group:Option<Uuid>=sqlx::query_scalar(
      "UPDATE recognition.semantic_groups SET state='running',claim=$2,started_at=clock_timestamp()
       WHERE id=(SELECT id FROM recognition.semantic_groups WHERE batch_id=$1
          AND (state='queued' OR (state='running' AND started_at<now()-interval '3 minutes'))
          ORDER BY id FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING id")
        .bind(batch).bind(token).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    if let Some(id) = group {
        return Ok(Claim::Run(id, token));
    }
    let waiting:bool=sqlx::query_scalar("SELECT EXISTS (SELECT FROM recognition.semantic_groups WHERE batch_id=$1 AND state<>'ready')")
        .bind(batch).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    Ok(if waiting { Claim::Waiting } else { Claim::Done })
}

#[derive(Deserialize)]
struct SharedFrame {
    frame: String,
    members: Vec<usize>,
}
#[derive(Deserialize)]
struct GroupResult {
    plans: Vec<SharedFrame>,
    requires_human_review: bool,
}
pub(super) struct Edge {
    item: Uuid,
    revision: i64,
    source: Uuid,
    peer: Uuid,
    label: String,
    peer_label: String,
    frame: String,
}

#[derive(sqlx::FromRow)]
struct GroupMember {
    id: Uuid,
    revision: i64,
    owner_id: Uuid,
    material: DbJson<Term>,
    profile: DbJson<Profile>,
}

pub(super) async fn propose(
    state: &AppState,
    access: &permissions::AdminAuthorization,
    batch: Uuid,
    gid: Uuid,
) -> Result<Vec<Edge>, AppError> {
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    let rows: Vec<GroupMember> = sqlx::query_as(
        "SELECT i.id,i.revision,s.owner_id,s.material,i.profile FROM recognition.items i
        JOIN recognition.current_sources s ON s.id=i.source_id
        WHERE i.batch_id=$1 AND i.semantic_group_id=$2 AND i.status='queued' AND s.unchanged
        ORDER BY s.meaning_id",
    )
    .bind(batch)
    .bind(gid)
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    if rows.len() < 2 {
        return Ok(vec![]);
    }
    let mut targets = vec![];
    let mut pools = vec![];
    for row in rows {
        let GroupMember {
            id: item,
            revision,
            owner_id: owner,
            material: DbJson(mut term),
            profile: DbJson(profile),
        } = row;
        access.require_owned_action("words.edit", owner)?;
        term.default_label.clone_from(&profile.short_definition);
        term.conflicts.extend(profile.avoid.iter().cloned());
        let pool = pool::ranked(&mut conn, batch, &term, &profile, "").await?;
        targets.push((item, revision, term, profile));
        pools.push(pool);
    }
    drop(conn);
    // Interleave candidate lists so the first target cannot exhaust the family budget.
    let mut terms = targets.iter().map(|t| t.2.peer()).collect::<Vec<_>>();
    let mut seen: HashSet<_> = terms.iter().map(|p| p.id).collect();
    for n in 0..36 {
        for pool in &pools {
            if let Some(p) = pool.get(n)
                && terms.len() < MAX_TERMS
                && seen.insert(p.id)
            {
                terms.push(p.peer());
            }
        }
    }
    if terms.len() < 4 {
        return Ok(vec![]);
    }
    let first = &targets[0].2;
    let response: GroupResult = if targets.iter().all(|row| row.3.role_only) {
        GroupResult {
            requires_human_review: true,
            plans: grammar::frames(&first.pos, &terms)
                .into_iter()
                .map(|(frame, members)| SharedFrame { frame, members })
                .take(10)
                .collect(),
        }
    } else {
        suggestions::send(state,"/group",&json!({
        "request_id":gid,"level":first.level,"pos":first.pos,"topic":topic(&first.pos,&targets[0].3.topic),
        "terms":terms.iter().map(|p|[&p.word,&p.british_word,&p.definition]).collect::<Vec<_>>(),
        "targets":(1..=targets.len()).collect::<Vec<_>>()
    })).await?
    };
    if !response.requires_human_review || response.plans.len() > 10 {
        return Err(suggestions::unavailable());
    }
    let mut edges = vec![];
    for plan in response.plans {
        let members: HashSet<_> = plan.members.iter().copied().collect();
        if plan.frame.matches("____").count() != 1
            || plan.frame.chars().count() > 160
            || members.len() != plan.members.len()
            || members.len() < 4
            || members.iter().any(|&n| n == 0 || n > terms.len())
        {
            continue;
        }
        for (index, (item, revision, term, _)) in targets.iter().enumerate() {
            if !members.contains(&(index + 1)) {
                continue;
            }
            let peers: Vec<_> = plan
                .members
                .iter()
                .map(|n| &terms[n - 1])
                .filter(|p| {
                    p.entry_id != term.entry_id
                        && pools[index]
                            .iter()
                            .any(|v| v.id == p.id && v.default_label == p.definition)
                })
                .collect();
            if peers.len() < 3 {
                continue;
            }
            for p in peers {
                edges.push(Edge {
                    item: *item,
                    revision: *revision,
                    source: term.id,
                    peer: p.id,
                    label: term.default_label.clone(),
                    peer_label: p.definition.clone(),
                    frame: plan.frame.clone(),
                });
            }
        }
    }
    Ok(edges)
}

pub(super) async fn finish(
    tx: &mut Tx<'_>,
    access: &permissions::AdminAuthorization,
    batch: Uuid,
    gid: Uuid,
    token: Uuid,
    result: Result<Vec<Edge>, AppError>,
) -> Result<(), AppError> {
    let status = if result.is_ok() { "ready" } else { "failed" };
    let updated=sqlx::query("UPDATE recognition.semantic_groups SET state=$1,claim=NULL WHERE id=$2 AND batch_id=$3 AND claim=$4 AND state='running'")
    .bind(status).bind(gid).bind(batch).bind(token).execute(&mut **tx).await.map_err(AppError::internal)?;
    if updated.rows_affected() == 0 {
        return Ok(());
    }
    if let Ok(edges) = result {
        for edge in edges {
            sqlx::query("INSERT INTO recognition.distractor_relations(item_id,revision,source_id,peer_id,label,peer_label,kind,frame)
           SELECT i.id,i.revision,s.id,p.id,$5,$6,'proposal',$7 FROM recognition.items i
           JOIN recognition.current_sources s ON s.id=i.source_id AND s.unchanged
           JOIN recognition.pool_sources p ON p.batch_id=i.batch_id AND p.id=$4 AND p.definition=$6
           WHERE i.id=$1 AND i.revision=$2 AND i.source_id=$3 AND i.status='queued'
             AND i.semantic_group_id=$8 AND ($9 OR s.owner_id=$10) ON CONFLICT DO NOTHING")
           .bind(edge.item).bind(edge.revision).bind(edge.source).bind(edge.peer).bind(edge.label).bind(edge.peer_label).bind(edge.frame).bind(gid)
           .bind(access.is_super_admin||access.has("words.edit_others")).bind(access.admin_id)
           .execute(&mut **tx).await.map_err(AppError::internal)?;
        }
    } else {
        sqlx::query("UPDATE recognition.batches SET paused=true WHERE id=$1")
            .bind(batch)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    Ok(())
}

pub(super) async fn hints(
    conn: &mut sqlx::PgConnection,
    item: Uuid,
    t: &Term,
    peers: &[Term],
) -> Result<Vec<Value>, AppError> {
    let rows: Vec<(String, Uuid, String)> = sqlx::query_as(
        "SELECT r.frame,r.peer_id,r.peer_label FROM recognition.distractor_relations r
    JOIN recognition.items i ON i.id=r.item_id AND i.source_id=r.source_id
    WHERE r.item_id=$1 AND r.kind='proposal' AND r.label=$2
    ORDER BY r.frame,md5(r.peer_id::text||i.id::text)",
    )
    .bind(item)
    .bind(&t.default_label)
    .fetch_all(conn)
    .await
    .map_err(AppError::internal)?;
    let mut plans = BTreeMap::new();
    for (frame, id, label) in rows {
        if let Some(n) = peers
            .iter()
            .position(|p| p.id == id && p.default_label == label)
        {
            plans.entry(frame).or_insert_with(Vec::new).push(n + 1);
        }
    }
    Ok(plans
        .into_iter()
        .filter(|(_, p)| p.len() >= 3)
        .take(2)
        .map(|(frame, choices)| json!({"frame":frame,"choices":choices[..3]}))
        .collect())
}
