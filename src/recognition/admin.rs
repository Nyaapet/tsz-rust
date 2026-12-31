use super::material::{Proposal, Term};
use super::*;
use permissions::AdminAuthorization as Access;
use std::collections::{BTreeSet, HashSet};

async fn writer(
    state: &AppState,
    actor: &AdminAuth,
    headers: &HeaderMap,
    permission: &str,
) -> Result<(Tx<'static>, Access), AppError> {
    let (_, run) = crate::test_resources::scoped_write(state, headers, actor.subject)?;
    crate::test_resources::require_same_run(None, run.as_deref())?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, actor, permission).await?;
    let access = permissions::lock(&mut tx, actor.subject).await?;
    access.require("words.access")?;
    Ok((tx, access))
}
async fn read_access(state: &AppState, actor: &AdminAuth) -> Result<Access, AppError> {
    let access = permissions::load(state, actor).await?;
    access.require("words.access")?;
    access
        .require("words.publish")
        .or_else(|_| access.require("words.edit"))?;
    Ok(access)
}
fn permission_to_review(a: &Access, owner: Uuid) -> bool {
    a.require_owned_action("words.publish", owner).is_ok()
}

async fn prior(
    tx: &mut Tx<'_>,
    actor: Uuid,
    id: Uuid,
    body: &Value,
) -> Result<Option<Value>, AppError> {
    if id.is_nil() {
        return Err(invalid("请求标识无效"));
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("recognition:{actor}:{id}"))
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let row: Option<(Value, Value)> = sqlx::query_as(
        "SELECT request,response FROM recognition.receipts WHERE actor=$1 AND request_id=$2",
    )
    .bind(actor)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    match row {
        Some((old, _)) if old != *body => Err(AppError::conflict(
            ErrorCode::IdempotencyConflict,
            None,
            "请求标识已用于其他操作",
        )),
        Some((_, r)) => Ok(Some(r)),
        None => Ok(None),
    }
}
async fn receipt(
    tx: &mut Tx<'_>,
    actor: Uuid,
    id: Uuid,
    body: Value,
    response: Value,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO recognition.receipts(actor,request_id,request,response) VALUES($1,$2,$3,$4)",
    )
    .bind(actor)
    .bind(id)
    .bind(body)
    .bind(response)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

const MISSING:&str=" FROM learning_source.current_publications c
 JOIN lexicon_next.publications p ON p.id=c.publication_id
 JOIN lexicon_next.entries e ON e.id=c.entry_id AND p.entry_id=e.id
 WHERE c.is_next AND c.teaching_eligible AND e.kind='word' AND e.target_language='en'
 AND e.medium_locale='zh-Hans' AND NOT EXISTS(SELECT FROM private_practice.copies WHERE entry_id=c.entry_id)
 AND NOT EXISTS(SELECT FROM recognition.indexed WHERE publication_id=c.publication_id AND lifecycle_revision=e.lifecycle_revision)";
async fn remaining(conn: &mut sqlx::PgConnection) -> Result<i64, AppError> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {MISSING}")))
        .fetch_one(conn)
        .await
        .map_err(AppError::internal)
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/recognition/index",tag="admin-lexicon-next",operation_id="index_recognition_sources",security(("bearer_auth"=[])),responses((status=200,body=RecognitionIndex),(status=401),(status=403),(status=409)))]
pub(crate) async fn index(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
) -> Result<Json<RecognitionIndex>, AppError> {
    let (mut tx, _) = writer(&state, &auth, &headers, "words.edit").await?;
    crate::lexicon_next::lock_list_writers(&mut tx).await?;
    let sources:Vec<(Uuid,Uuid,Value,Value,i64)>=sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT c.entry_id,c.publication_id,c.snapshot,p.snapshot,e.lifecycle_revision {MISSING} ORDER BY c.entry_id LIMIT 250")))
        .fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    let mut indexed = 0;
    let mut material = vec![];
    for (entry, publication, student, snapshot, lifecycle) in sources {
        let inserted = sqlx::query(
            "INSERT INTO recognition.indexed(publication_id,lifecycle_revision) VALUES($1,$2)
             ON CONFLICT (publication_id) DO UPDATE SET lifecycle_revision=$2,indexed_at=now()
             WHERE recognition.indexed.lifecycle_revision<>$2",
        )
        .bind(publication)
        .bind(lifecycle)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if inserted.rows_affected() == 1 {
            material.extend(material::project(entry, publication, student, snapshot)?);
            indexed += 1;
        }
    }
    if !material.is_empty() {
        sqlx::query("INSERT INTO recognition.sources(id,entry_id,publication_id,meaning_id,level,entry_level,pos,word,definition,context_only,material,lifecycle_revision)
         SELECT (x->>'id')::uuid,(x->>'entry_id')::uuid,(x->>'publication_id')::uuid,(x->>'meaning_id')::uuid,
         x->>'level',x->>'entry_level',x->>'pos',x->>'word',x->>'default_label',(x->>'context_only')::boolean,x,idx.lifecycle_revision
         FROM jsonb_array_elements($1) x JOIN recognition.indexed idx ON idx.publication_id=(x->>'publication_id')::uuid").bind(DbJson(&material)).execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    let remaining = remaining(&mut tx).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(RecognitionIndex { indexed, remaining }))
}

const BATCHES: &str = "SELECT b.id,b.created_at,b.level,b.use_ai,b.paused,b.pool_ready,b.gap_only,
 (SELECT count(*) FROM recognition.semantic_groups g WHERE g.batch_id=b.id) AS group_total,
 (SELECT count(*) FROM recognition.semantic_groups g WHERE g.batch_id=b.id AND g.state='ready') AS group_ready,
 (SELECT count(*) FROM recognition.semantic_groups g WHERE g.batch_id=b.id AND g.state='failed') AS group_failed,
 count(*) FILTER(WHERE i.profile IS NOT NULL) prepared,
 count(i.id) AS total,count(*) FILTER(WHERE status='queued') queued,
 count(*) FILTER(WHERE status='running') running,count(*) FILTER(WHERE status='review') review,
 count(*) FILTER(WHERE status='approved') approved,count(*) FILTER(WHERE status='failed') failed,
 count(*) FILTER(WHERE status='stale') stale
 FROM recognition.batches b LEFT JOIN recognition.items i ON b.id=i.batch_id
 WHERE ($1::uuid IS NULL OR b.id=$1) AND ($2::uuid IS NULL OR b.creator=$2)
 GROUP BY b.id ORDER BY b.created_at DESC LIMIT 50";
async fn batch(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<RecognitionBatch, AppError> {
    sqlx::query_as(BATCHES)
        .bind(id)
        .bind(None::<Uuid>)
        .fetch_optional(conn)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("批次不存在"))
}
#[utoipa::path(get,path="/api/v1/admin/lexicon-next/recognition/overview",tag="admin-lexicon-next",operation_id="recognition_overview",security(("bearer_auth"=[])),responses((status=200,body=RecognitionOverview),(status=401),(status=403)))]
pub(crate) async fn overview(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Json<RecognitionOverview>, AppError> {
    let access = read_access(&state, &auth).await?;
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    let remaining = remaining(&mut conn).await?;
    let levels = sqlx::query_as(
        "SELECT s.level,count(DISTINCT s.entry_id) words,count(*) meanings,
        count(DISTINCT l.entry_id) ready,count(*) FILTER(WHERE NOT s.unchanged) conflicts
        FROM recognition.current_sources s LEFT JOIN recognition.live l ON s.id=l.source_id
        GROUP BY s.level ORDER BY array_position(public.cefr_levels_through('C2'),s.level)",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    let batches = sqlx::query_as(BATCHES)
        .bind(None::<Uuid>)
        .bind((!access.is_super_admin).then_some(auth.subject))
        .fetch_all(&mut *conn)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(RecognitionOverview {
        remaining,
        levels,
        batches,
        categories: material::categories(),
        ai_available: state.vocabulary_agent.is_some(),
    }))
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/recognition/batches",tag="admin-lexicon-next",operation_id="create_recognition_batch",request_body=RecognitionCreate,security(("bearer_auth"=[])),responses((status=200,body=RecognitionBatch),(status=401),(status=403),(status=409),(status=422),(status=503)))]
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(input): ApiJson<RecognitionCreate>,
) -> Result<Json<RecognitionBatch>, AppError> {
    let levels = match (&input.level, &input.levels) {
        (Some(_), Some(_)) => return Err(invalid("请使用单个等级或等级列表")),
        (Some(l), None) => Some(vec![l.clone()]),
        (None, list) => list.clone(),
    };
    if (input.gap_only && input.entry_id.is_some())
        || input.entry_ids.as_ref().is_some_and(|ids| {
            !input.gap_only
                || ids.is_empty()
                || ids.len() > 1500
                || ids.iter().any(Uuid::is_nil)
                || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        })
    {
        return Err(invalid("补缺范围必须是明确、互异的词条集合"));
    }
    if input.grammar_only && (!input.gap_only || !input.use_ai) {
        return Err(invalid("语法词专项仅用于 AI 补缺"));
    }
    if !(1..=1500).contains(&input.limit)
        || levels.as_ref().is_some_and(|ls| {
            ls.is_empty()
                || ls.len() > crate::cefr::LEVELS.len()
                || ls.iter().any(|l| crate::cefr::rank(l).is_none())
                || ls.iter().collect::<BTreeSet<_>>().len() != ls.len()
        })
    {
        return Err(invalid("请选择等级和 1 至 1500 个义项"));
    }
    let (mut tx, a) = writer(&state, &auth, &headers, "words.edit").await?;
    let body = json!({"create":input});
    if let Some(resp) = prior(&mut tx, auth.subject, input.request_id, &body).await? {
        return Ok(Json(
            batch(
                &mut tx,
                serde_json::from_value(resp).map_err(AppError::internal)?,
            )
            .await?,
        ));
    }
    if input.use_ai && state.vocabulary_agent.is_none() {
        return Err(suggestions::unavailable());
    }
    crate::lexicon_next::lock_list_writers(&mut tx).await?;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO recognition.batches(id,creator,level,use_ai,gap_only) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(id)
    .bind(auth.subject)
    .bind(levels.as_ref().map(|values| values.join(" / ")))
    .bind(input.use_ai)
    .bind(input.gap_only)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let all = a.is_super_admin || a.has("words.edit_others");
    let affected = if input.gap_only {
        relations::enqueue_gaps(&mut tx, id, &levels, &input, auth.subject, all).await?
    } else {
        // Transfer only unedited, incomplete rule proposals. Keep the original
        // suggestions for audit and never repurpose a claim from a paid batch.
        let carried = if input.use_ai {
            sqlx::query("WITH gaps AS (
            SELECT i.id FROM recognition.items i JOIN recognition.batches b ON b.id=i.batch_id
            JOIN recognition.current_sources s ON s.id=i.source_id
            WHERE i.status='review' AND NOT b.use_ai AND i.reviewer IS NULL
              AND cardinality(i.issues)>0 AND s.unchanged AND ($2::text[] IS NULL OR s.level=ANY($2))
              AND ($3::uuid IS NULL OR s.entry_id=$3) AND ($4 OR s.owner_id=$5)
              AND ($3::uuid IS NOT NULL OR NOT EXISTS(SELECT FROM recognition.live l WHERE l.source_id=s.id))
            ORDER BY i.updated_at,i.id LIMIT $6 FOR UPDATE OF i SKIP LOCKED
          ), retired AS (
            UPDATE recognition.items SET status='replaced',revision=revision+1,updated_at=now()
              WHERE id IN (SELECT id FROM gaps) RETURNING source_id
          ) INSERT INTO recognition.items(id,batch_id,source_id,status)
          SELECT gen_random_uuid(),$1,source_id,'queued' FROM retired")
          .bind(id).bind(&levels).bind(input.entry_id).bind(all).bind(auth.subject).bind(input.limit)
          .execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected()
        } else {
            0
        };
        carried+sqlx::query("INSERT INTO recognition.items(id,batch_id,source_id,status)
       SELECT gen_random_uuid(),$1,s.id,'queued' FROM recognition.current_sources s
        WHERE ($2::text[] IS NULL OR s.level=ANY($2)) AND ($3::uuid IS NULL OR s.entry_id=$3)
        AND ($4 OR owner_id=$5) AND s.unchanged
        AND NOT EXISTS(SELECT FROM recognition.items i WHERE i.source_id=s.id AND i.status IN ('queued','running','review','failed'))
        AND ($3::uuid IS NOT NULL OR NOT EXISTS(SELECT FROM recognition.live l WHERE l.source_id=s.id))
        ORDER BY (SELECT max(updated_at) FROM recognition.items WHERE source_id=s.id) NULLS FIRST,s.entry_id,s.meaning_id LIMIT $6 ON CONFLICT DO NOTHING")
        .bind(id).bind(&levels).bind(input.entry_id).bind(all).bind(auth.subject).bind(i64::from(input.limit)-carried as i64)
        .execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected()
    };
    if affected == 0 {
        return Err(conflict(
            "没有待补齐的义项，请先扫描词库，或查看进行中的批次和未发布编辑",
        ));
    }
    receipt(&mut tx, auth.subject, input.request_id, body, json!(id)).await?;
    permissions::service::audit(
        &mut tx,
        auth.subject,
        input.request_id,
        "recognition.create",
        "recognition_batch",
        id,
        json!({"count":affected,"use_ai":input.use_ai}),
    )
    .await?;
    let result = batch(&mut tx, id).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(result))
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: Uuid,
    batch_id: Uuid,
    owner_id: Uuid,
    source: DbJson<Term>,
    status: String,
    revision: i64,
    draft: Option<DbJson<Proposal>>,
    issues: Vec<String>,
    note: String,
    stale: bool,
    total: i64,
}
#[utoipa::path(get,path="/api/v1/admin/lexicon-next/recognition/items",tag="admin-lexicon-next",operation_id="list_recognition_items",params(RecognitionFilter),security(("bearer_auth"=[])),responses((status=200,body=RecognitionPage),(status=401),(status=403)))]
pub(crate) async fn items(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(input): ApiQuery<RecognitionFilter>,
) -> Result<Json<RecognitionPage>, AppError> {
    let a = read_access(&state, &auth).await?;
    let rows:Vec<ItemRow>=sqlx::query_as("SELECT i.id,i.batch_id,e.owner_id,s.material AS source,i.status,i.revision,i.draft,i.issues,i.note,
     (c.id IS NULL OR (i.status<>'approved' AND NOT c.unchanged) OR (i.status='approved' AND NOT EXISTS(SELECT 1 FROM recognition.live l WHERE l.id=i.id))) stale,count(*) OVER() AS total
     FROM recognition.items i JOIN recognition.sources s ON i.source_id=s.id JOIN lexicon_next.entries e ON e.id=s.entry_id
      LEFT JOIN recognition.current_sources c ON c.id=i.source_id
      WHERE ($1::uuid IS NULL OR i.batch_id=$1) AND ($2::uuid IS NULL OR e.id=$2)
      AND ($3::text IS NULL OR i.status=$3) AND ($4::text IS NULL OR s.level=$4)
      AND ($5='' OR strpos(lower(s.word),lower($5))>0) AND ($6 OR e.owner_id=$7)
      ORDER BY i.updated_at DESC,i.id LIMIT 20 OFFSET $8")
      .bind(input.batch_id).bind(input.entry_id).bind(input.status).bind(input.level).bind(input.q.unwrap_or_default().trim())
      .bind(a.is_super_admin||a.has("words.edit_others")).bind(auth.subject)
      .bind(i64::from(input.page.unwrap_or(1).saturating_sub(1))*20).fetch_all(&state.pool).await.map_err(AppError::internal)?;
    let total = rows.first().map(|r| r.total).unwrap_or(0);
    let items = rows
        .into_iter()
        .map(|r| RecognitionItem {
            id: r.id,
            batch_id: r.batch_id,
            source: r.source.0,
            status: r.status,
            revision: r.revision,
            draft: r.draft.map(|x| x.0),
            requires_correction: r.issues.iter().any(|v| v.starts_with("AI · ")),
            issues: r.issues,
            note: r.note,
            stale: r.stale,
            can_edit: a.require_owned_action("words.edit", r.owner_id).is_ok(),
            can_approve: permission_to_review(&a, r.owner_id),
        })
        .collect();
    Ok(Json(RecognitionPage { total, items }))
}
#[utoipa::path(get,path="/api/v1/admin/lexicon-next/recognition/options",tag="admin-lexicon-next",operation_id="recognition_options",params(RecognitionSearch),security(("bearer_auth"=[])),responses((status=200,body=Vec<RecognitionPeer>),(status=401),(status=403),(status=404)))]
pub(crate) async fn options(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(input): ApiQuery<RecognitionSearch>,
) -> Result<Json<Vec<RecognitionPeer>>, AppError> {
    let access = read_access(&state, &auth).await?;
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    let source: DbJson<Term> =
        sqlx::query_scalar("SELECT material FROM recognition.current_sources WHERE id=$1")
            .bind(input.source_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("发布来源已变化"))?;
    let search = input.q.as_deref().unwrap_or("").trim();
    // A reviewer must see the same provisional labels as the generated question.
    // Restrict the draft pool to the current visible, pending item.
    let frozen: Option<(Uuid, DbJson<suggestions::Profile>)> = sqlx::query_as(
        "SELECT i.batch_id,i.profile FROM recognition.items i
       JOIN recognition.batches b ON b.id=i.batch_id AND b.pool_ready
       JOIN recognition.current_sources s ON s.id=i.source_id
       WHERE i.source_id=$1 AND i.status IN ('review','failed') AND i.profile IS NOT NULL
         AND ($2 OR s.owner_id=$3)",
    )
    .bind(input.source_id)
    .bind(access.is_super_admin || access.has("words.edit_others"))
    .bind(auth.subject)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    let candidates = if let Some((batch, DbJson(profile))) = frozen {
        let mut term = source.0;
        term.default_label.clone_from(&profile.short_definition);
        term.conflicts.extend(profile.avoid.iter().cloned());
        pool::ranked(&mut conn, batch, &term, &profile, search).await?
    } else {
        material::alternatives(&mut conn, &source, search).await?
    };
    Ok(Json(candidates.iter().take(40).map(Term::peer).collect()))
}

async fn lock_batch(tx: &mut Tx<'_>, a: &Access, id: Uuid) -> Result<(bool, bool), AppError> {
    let row: Option<(Uuid, bool, bool)> = sqlx::query_as(
        "SELECT creator,use_ai,paused FROM recognition.batches WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    match row {
        Some((creator, ai, paused)) if creator == a.admin_id || a.is_super_admin => {
            Ok((ai, paused))
        }
        _ => Err(AppError::not_found("未找到可操作的批次")),
    }
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/recognition/batches/{id}/control",tag="admin-lexicon-next",operation_id="control_recognition_batch",params(("id"=Uuid,Path)),request_body=RecognitionChange,security(("bearer_auth"=[])),responses((status=200,body=RecognitionBatch),(status=401),(status=403),(status=404),(status=409)))]
pub(crate) async fn control(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<RecognitionChange>,
) -> Result<Json<RecognitionBatch>, AppError> {
    let (mut tx, a) = writer(&state, &auth, &headers, "words.edit").await?;
    lock_batch(&mut tx, &a, id).await?;
    let paused = matches!(input.action, RecognitionControl::Pause);
    sqlx::query("UPDATE recognition.batches SET paused=$1 WHERE id=$2")
        .bind(paused)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    if matches!(input.action, RecognitionControl::Retry) {
        sqlx::query("UPDATE recognition.semantic_groups SET state='queued',claim=NULL WHERE batch_id=$1 AND state='failed'")
            .bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
        sqlx::query("UPDATE recognition.items SET status='queued',revision=revision+1,updated_at=now(),claim=NULL WHERE batch_id=$1 AND status='failed'").bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    let result = batch(&mut tx, id).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(result))
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/recognition/batches/{id}/step",tag="admin-lexicon-next",operation_id="process_recognition_batch",params(("id"=Uuid,Path)),security(("bearer_auth"=[])),responses((status=200,body=RecognitionBatch),(status=401),(status=403),(status=404),(status=409),(status=503)))]
pub(crate) async fn step(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<RecognitionBatch>, AppError> {
    let (mut tx, a) = writer(&state, &auth, &headers, "words.edit").await?;
    let (ai, paused) = lock_batch(&mut tx, &a, id).await?;
    if paused {
        return Ok(Json(batch(&mut tx, id).await?));
    }
    let profiling = ai && pool::profiling(&mut tx, id).await?;
    if ai && !profiling {
        match groups::claim(&mut tx, id).await? {
            groups::Claim::Done => {}
            groups::Claim::Waiting => return Ok(Json(batch(&mut tx, id).await?)),
            groups::Claim::Run(gid, token) => {
                tx.commit().await.map_err(AppError::internal)?;
                let result = groups::propose(&state, &a, id, gid).await;
                let (mut tx, access) = writer(&state, &auth, &headers, "words.edit").await?;
                lock_batch(&mut tx, &access, id).await?;
                groups::finish(&mut tx, &access, id, gid, token, result).await?;
                let progress = batch(&mut tx, id).await?;
                tx.commit().await.map_err(AppError::internal)?;
                return Ok(Json(progress));
            }
        }
    }
    let claim = Uuid::now_v7();
    let jobs:Vec<(Uuid,Uuid)>=sqlx::query_as("UPDATE recognition.items SET claim=$2,status='running',updated_at=clock_timestamp()
       WHERE id IN(SELECT id FROM recognition.items WHERE batch_id=$1 AND (NOT $4 OR profile IS NULL) AND
       (status='queued' OR (status='running' AND updated_at<now()-interval '3 minutes')) ORDER BY id LIMIT $3 FOR UPDATE SKIP LOCKED)
       RETURNING id,source_id").bind(id).bind(claim).bind(if ai{1i64}else{12}).bind(profiling).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    if jobs.is_empty() {
        return Ok(Json(batch(&mut tx, id).await?));
    }
    tx.commit().await.map_err(AppError::internal)?;
    // Do not hold an authorization, publication or database lock during inference.
    for (item, source_id) in jobs {
        let pending = prepare(&state, &a, id, item, source_id, ai, profiling).await;
        let (mut tx, access) = writer(&state, &auth, &headers, "words.edit").await?;
        let row: Option<(Uuid, DbJson<Term>)> = sqlx::query_as(
            "SELECT owner_id,material FROM recognition.current_sources WHERE id=$1 AND unchanged",
        )
        .bind(source_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let mut assembly = None;
        let (status, draft, issues) = match (row, pending) {
            (Some((owner, _)), Ok(Work::Profile(profile))) => {
                access.require_owned_action("words.edit", owner)?;
                sqlx::query("UPDATE recognition.items SET profile=$3,status='queued',claim=NULL,issues='{}',updated_at=clock_timestamp() WHERE id=$1 AND claim=$2 AND status='running'")
                 .bind(item).bind(claim).bind(DbJson(profile)).execute(&mut *tx).await.map_err(AppError::internal)?;
                tx.commit().await.map_err(AppError::internal)?;
                continue;
            }
            (Some((owner, term)), Ok(Work::Question(d, mut issues, assessment))) => {
                assembly = assessment;
                access.require_owned_action("words.edit", owner)?;
                if pool::check_collision(&mut tx, &term, &d).await? {
                    issues.push("相同题干已用于其他义项，请补充能区分含义的语境".into());
                }
                ("review", Some(d), issues)
            }
            (Some(_), Err(_)) => (
                "failed",
                None,
                vec!["生成未完成，可重试或改为人工处理。请核实模型服务与用量回执。".into()],
            ),
            _ => (
                "stale",
                None,
                vec!["词条已有新版本或存在未发布的修改".into()],
            ),
        };
        let ids = draft
            .iter()
            .flat_map(|x| x.distractors.iter().map(|p| p.id))
            .collect::<Vec<_>>();
        let finished=sqlx::query("UPDATE recognition.items SET status=$3,draft=$4,issues=$5,peers=$6,assembly=$7,revision=revision+1,claim=NULL,updated_at=now()
                     WHERE id=$1 AND claim=$2 AND status='running'")
            .bind(item).bind(claim).bind(status).bind(draft.map(DbJson)).bind(&issues).bind(ids).bind(assembly.map(DbJson))
            .execute(&mut *tx).await.map_err(AppError::internal)?;
        if finished.rows_affected() == 1 && status == "review" && issues.is_empty() {
            relations::record(&mut tx, item, None).await?;
        }
        if finished.rows_affected() == 1 && ai && status == "failed" {
            sqlx::query("UPDATE recognition.batches SET paused=true WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        }
        tx.commit().await.map_err(AppError::internal)?;
    }
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    Ok(Json(batch(&mut conn, id).await?))
}
enum Work {
    Profile(suggestions::Profile),
    Question(Proposal, Vec<String>, Option<Value>),
}
async fn prepare(
    state: &AppState,
    a: &Access,
    batch: Uuid,
    item: Uuid,
    source_id: Uuid,
    ai: bool,
    profiling: bool,
) -> Result<Work, AppError> {
    let (source, pool, profile, patterns) = {
        let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
        let (owner, DbJson(t)): (Uuid, DbJson<Term>) = sqlx::query_as(
            "SELECT owner_id,material FROM recognition.current_sources WHERE id=$1 AND unchanged",
        )
        .bind(source_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| conflict("来源已变更"))?;
        a.require_owned_action("words.edit", owner)?;
        if profiling {
            drop(conn);
            return Ok(Work::Profile(suggestions::prepare(state, item, &t).await?));
        }
        if ai {
            let DbJson(p): DbJson<suggestions::Profile> =
                sqlx::query_scalar("SELECT profile FROM recognition.items WHERE id=$1")
                    .bind(item)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(AppError::internal)?;
            let mut term = t;
            term.default_label.clone_from(&p.short_definition);
            term.conflicts.extend(p.avoid.iter().cloned());
            let pool = pool::ranked(&mut conn, batch, &term, &p, "").await?;
            let mut hints = if p.anchor.is_some() {
                vec![]
            } else if p.role_only {
                grammar::patterns(&term, &pool)
            } else {
                groups::hints(&mut conn, item, &term, &pool).await?
            };
            if !p.role_only && p.anchor.is_none() {
                for seed in pool::patterns(&mut conn, &term, &pool).await? {
                    if !hints.contains(&seed) && hints.len() < 4 {
                        hints.push(seed)
                    }
                }
            }
            (term, pool, Some(p), hints)
        } else {
            let pool = material::alternatives(&mut conn, &t, "").await?;
            (t, pool, None, vec![])
        }
    };
    let (draft, mut flags, assessment) = if let Some(profile) = profile {
        suggestions::suggest(state, item, &source, &pool, &profile, &patterns).await?
    } else {
        (material::plan(&source, &pool), Vec::new(), None)
    };
    let peers = draft
        .distractors
        .iter()
        .filter_map(|x| pool.iter().find(|p| p.id == x.id).cloned())
        .collect::<Vec<_>>();
    flags.extend(material::diagnose(&source, &draft, &peers));
    Ok(Work::Question(draft, flags, assessment))
}

#[derive(sqlx::FromRow)]
struct Pending {
    batch_id: Uuid,
    owner_id: Uuid,
    revision: i64,
    status: String,
    draft: Option<DbJson<Proposal>>,
    source: DbJson<Term>,
    unchanged: Option<bool>,
    veto: Option<DbJson<(Proposal, Vec<String>)>>,
    assembly: Option<DbJson<serde_json::Value>>,
    issues: Vec<String>,
}

fn same_content(a: &Proposal, b: &Proposal) -> bool {
    let normalized = |v: &str| {
        v.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let ids = |d: &Proposal| d.distractors.iter().map(|p| p.id).collect::<BTreeSet<_>>();
    normalized(&a.us_sentence) == normalized(&b.us_sentence)
        && normalized(&a.gb_sentence) == normalized(&b.gb_sentence)
        && a.short_definition == b.short_definition
        && ids(a) == ids(b)
}
async fn decide(
    tx: &mut Tx<'_>,
    access: &Access,
    cmd: &RecognitionDecision,
    action: RecognitionAction,
    note: &str,
    auto_publish: bool,
) -> Result<(), AppError> {
    let row:Pending=sqlx::query_as("SELECT i.batch_id,e.owner_id,i.revision,i.status,i.draft,i.issues,i.assembly->'original_veto' AS veto,i.assembly,s.material AS source,c.unchanged FROM recognition.items i JOIN recognition.sources s ON s.id=i.source_id
        JOIN lexicon_next.entries e ON e.id=s.entry_id LEFT JOIN recognition.current_sources c ON c.id=s.id
        WHERE i.id=$1 FOR UPDATE OF i").bind(cmd.item_id).fetch_optional(&mut **tx).await.map_err(AppError::internal)?.ok_or_else(||AppError::not_found("审核项不存在"))?;
    if row.revision != cmd.revision {
        return Err(conflict("审核项已更新，请刷新后核对"));
    }
    let publishing = matches!(
        action,
        RecognitionAction::Approve | RecognitionAction::Withdraw
    );
    let bypass_quality = auto_publish && action == RecognitionAction::Approve;
    if bypass_quality && !access.is_super_admin {
        return Err(invalid("自动发布模式仅限超级管理员"));
    }
    if publishing {
        access.require_owned_action("words.publish", row.owner_id)?;
    } else {
        access.require_owned_action("words.edit", row.owner_id)?;
    }
    let target = &row.source.0;
    let previous = row.draft.map(|r| r.0);
    // Keep the rejected content on its first edit. All later saves compare
    // to that proposal, not to the last (possibly incomplete) manual edit.
    let veto = row.veto.or_else(|| {
        let warnings: Vec<_> = row
            .issues
            .into_iter()
            .filter(|v| v.starts_with("AI · "))
            .collect();
        previous
            .as_ref()
            .filter(|_| !warnings.is_empty())
            .map(|p| DbJson((p.clone(), warnings)))
    });
    let mut draft = previous.clone();
    let mut issues = vec![];
    let status = match action {
        RecognitionAction::Withdraw if row.status == "approved" => "withdrawn",
        RecognitionAction::Reject
            if matches!(
                row.status.as_str(),
                "review" | "failed" | "queued" | "stale"
            ) =>
        {
            "rejected"
        }
        RecognitionAction::Save | RecognitionAction::Approve
            if matches!(row.status.as_str(), "review" | "failed") =>
        {
            let published_snapshot_import = row
                .assembly
                .as_ref()
                .and_then(|v| v.0.get("source"))
                .and_then(serde_json::Value::as_str)
                == Some("published_snapshot_preview");
            if row.unchanged != Some(true) && !(bypass_quality && published_snapshot_import) {
                return Err(conflict("词条已更新或有未发布编辑，请基于最新版本处理"));
            }
            let mut d = cmd.draft.clone().ok_or_else(|| invalid("请提交练习资料"))?;
            if Some(&d) != previous.as_ref() {
                access.require_owned_action("words.edit", row.owner_id)?;
            }
            if d.category.len() > 100
                || d.short_definition.len() > 120
                || d.us_sentence.len() > 640
                || d.gb_sentence.len() > 640
                || d.distractors.len() > 3
            {
                return Err(invalid("练习资料超出长度限制"));
            }
            let mut peers = vec![];
            for r in &mut d.distractors {
                let snapshot_source = bypass_quality && published_snapshot_import;
                let query = if snapshot_source {
                    // Imported read-only previews carry IDs from the published
                    // snapshot, while their temporary batch has no pool rows.
                    // Source IDs are immutable, so resolve them across batches.
                    "SELECT material FROM recognition.pool_sources WHERE id=$1
                     UNION ALL SELECT material FROM recognition.peer_sources WHERE id=$1
                     UNION ALL SELECT material FROM recognition.current_sources WHERE id=$1 LIMIT 1"
                } else {
                    "SELECT material FROM recognition.pool_sources WHERE id=$1 AND batch_id=$2 AND definition=$3
                     UNION ALL SELECT material FROM recognition.peer_sources WHERE id=$1 AND definition=$3 LIMIT 1"
                };
                let mut source_query = sqlx::query_scalar::<_, DbJson<Term>>(query).bind(r.id);
                if !snapshot_source {
                    source_query = source_query.bind(row.batch_id).bind(&r.definition);
                }
                let DbJson(p): DbJson<Term> = source_query
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(AppError::internal)?
                    .ok_or_else(|| conflict("干扰项来源变化，请重新选择"))?;
                if *r != p.peer() {
                    if bypass_quality && published_snapshot_import {
                        *r = p.peer();
                    } else {
                        return Err(conflict("干扰项与发布资料不符"));
                    }
                }
                peers.push(p);
            }
            if !bypass_quality {
                issues = material::diagnose(target, &d, &peers);
                if pool::check_collision(tx, target, &d).await? {
                    issues.push("相同题干已用于其他义项，请更换语境".into());
                }
                // An AI veto stays attached until an editor changes the actual question.
                if let Some(DbJson((original, warnings))) = &veto
                    && same_content(original, &d)
                {
                    issues.extend(warnings.iter().cloned());
                }
            }
            draft = Some(d);
            if action == RecognitionAction::Approve {
                let seen = cmd.credible.iter().copied().collect::<HashSet<_>>();
                if !cmd.usage_confirmed
                    || !cmd.unique_confirmed
                    || !cmd.locale_confirmed
                    || seen.len() < 2
                    || seen.iter().any(|&n| n >= 3)
                {
                    return Err(invalid(
                        "请核验英美例句、词性、唯一答案以及至少两个可信的干扰项",
                    ));
                }
                if peers.iter().enumerate().any(|(idx, peer)| {
                    !crate::cefr::within_level(&peer.level, &target.level)
                        && !seen.contains(&(idx as u8))
                }) {
                    return Err(invalid("请逐项确认跨级来源的中文短义适合本级学生"));
                }
                if !issues.is_empty() {
                    return Err(invalid(&issues.join("，")));
                }
                sqlx::query("UPDATE recognition.items SET status='replaced',revision=revision+1,updated_at=now() WHERE source_id=$1 AND status='approved'").bind(target.id).execute(&mut **tx).await.map_err(AppError::internal)?;
                "approved"
            } else {
                "review"
            }
        }
        _ => return Err(conflict("审核状态已变化")),
    };
    let peers = draft
        .iter()
        .flat_map(|d| d.distractors.iter().map(|p| p.id))
        .collect::<Vec<_>>();
    sqlx::query(
        "UPDATE recognition.items SET status=$2,draft=$3,peers=$4,issues=$5,note=$6,reviewer=$7,
        assembly=CASE WHEN $8::jsonb IS NULL OR assembly ? 'original_veto' THEN assembly
            ELSE jsonb_set(coalesce(assembly,'{}'::jsonb),'{original_veto}',$8) END,
        revision=revision+1,updated_at=clock_timestamp() WHERE id=$1",
    )
    .bind(cmd.item_id)
    .bind(status)
    .bind(draft.map(DbJson))
    .bind(peers)
    .bind(issues)
    .bind(note)
    .bind(access.admin_id)
    .bind(veto)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if status == "approved" {
        relations::record(tx, cmd.item_id, Some(&cmd.credible)).await?;
    }
    Ok(())
}
#[utoipa::path(post,path="/api/v1/admin/lexicon-next/recognition/review",tag="admin-lexicon-next",operation_id="review_recognition_items",request_body=RecognitionReview,security(("bearer_auth"=[])),responses((status=200,body=RecognitionReceipt),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub(crate) async fn review(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(mut input): ApiJson<RecognitionReview>,
) -> Result<Json<RecognitionReceipt>, AppError> {
    use RecognitionAction::*;
    let perm = if matches!(input.action, Approve | Withdraw) {
        "words.publish"
    } else {
        "words.edit"
    };
    let (mut tx, a) = writer(&state, &auth, &headers, perm).await?;
    let ids: BTreeSet<_> = input.items.iter().map(|i| i.item_id).collect();
    let note = input.note.as_deref().unwrap_or_default().trim().to_string();
    if ids.is_empty()
        || ids.len() > 50
        || ids.len() != input.items.len()
        || note.chars().count() > 500
    {
        return Err(invalid("每次审核 1 至 50 个不同义项，备注不超过 500 字"));
    }
    if matches!(input.action, Reject | Withdraw) && note.is_empty() {
        return Err(invalid("请填写退回或撤回的原因"));
    }
    input.items.sort_by_key(|i| i.item_id);
    let body = json!({"review":input});
    if let Some(resp) = prior(&mut tx, auth.subject, input.request_id, &body).await? {
        return Ok(Json(
            serde_json::from_value(resp).map_err(AppError::internal)?,
        ));
    }
    crate::lexicon_next::lock_list_writers(&mut tx).await?;
    if input.auto_publish && input.action != RecognitionAction::Approve {
        return Err(invalid("自动发布模式只支持批准操作"));
    }
    for cmd in &input.items {
        decide(&mut tx, &a, cmd, input.action, &note, input.auto_publish).await?;
    }
    if matches!(input.action, Approve) {
        let active: i64 =
            sqlx::query_scalar("SELECT count(*) FROM recognition.live WHERE id=ANY($1)")
                .bind(ids.iter().copied().collect::<Vec<_>>())
                .fetch_one(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        if active != ids.len() as i64 {
            return Err(conflict("同批短义发生冲突，请重新核对干扰项"));
        }
    }
    let answer = RecognitionReceipt {
        updated: ids.len() as i32,
    };
    receipt(&mut tx, auth.subject, input.request_id, body, json!(answer)).await?;
    permissions::service::audit(
        &mut tx,
        auth.subject,
        input.request_id,
        "recognition.review",
        "recognition_item",
        input.items[0].item_id,
        json!({"items":ids,"decision":input.action}),
    )
    .await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(answer))
}
