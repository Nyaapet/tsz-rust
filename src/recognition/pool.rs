//! Staged material is private to one run until a reviewer approves an exact question.
use super::{
    material::{Proposal, Term},
    suggestions::Profile,
    *,
};
use std::collections::HashSet;

pub(super) async fn profiling(tx: &mut Tx<'_>, batch: Uuid) -> Result<bool, AppError> {
    let ready: bool = sqlx::query_scalar("SELECT pool_ready FROM recognition.batches WHERE id=$1")
        .bind(batch)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    if ready {
        return Ok(false);
    }
    // The caller already owns the batch lock. A different worker may still be
    // waiting for a provider, so an empty SKIP LOCKED claim isn't a barrier.
    let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM recognition.items WHERE batch_id=$1 AND status IN ('queued','running','failed') AND profile IS NULL)")
       .bind(batch).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    if waiting {
        return Ok(true);
    }
    // On the test lexicon a misestimated CTE produced >77M comparisons.
    // This is a whole-inventory join, never a per-item lookup. Limit the
    // planner hint to this transaction and restore even a non-default value.
    let nested: String = sqlx::query_scalar("SHOW enable_nestloop")
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query("SET LOCAL enable_nestloop = off")
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    // Collapse repeated targets before joining published material. Expanding
    // two grades for hundreds of targets inside each correlated scan timed out.
    sqlx::query("WITH wanted AS MATERIALIZED (
          SELECT DISTINCT t.pos,unnest(public.cefr_levels_through(t.level)) AS level
          FROM recognition.items i JOIN recognition.sources t ON t.id=i.source_id
          WHERE i.batch_id=$1),
        published AS MATERIALIZED (
          SELECT id,pos,level,unchanged,jsonb_array_length(material->'definitions') AS defs
          FROM recognition.current_sources),
        available AS MATERIALIZED (
          SELECT id,definition,category FROM recognition.peer_sources)
      INSERT INTO recognition.pool(batch_id,source_id,definition,topic,suggested)
      SELECT $1,s.id,CASE WHEN v.suggested THEN i.profile->>'short_definition' ELSE a.definition END,
             COALESCE(i.profile->>'topic',a.category,''),v.suggested
      FROM published s
      LEFT JOIN recognition.items i ON i.source_id=s.id AND i.batch_id=$1
      LEFT JOIN available a ON a.id=s.id
      CROSS JOIN LATERAL (SELECT COALESCE(i.status='queued' AND s.unchanged
           AND (i.profile->>'independent'='true' OR
               (s.pos IN ('preposition','conjunction','pronoun','determiner','interjection')
                 AND s.defs>0))
           AND i.profile->>'short_definition'<>''
           AND NOT EXISTS(SELECT FROM recognition.items h WHERE h.source_id=s.id AND h.status='approved'
               AND h.draft->>'standalone_gloss'='true'),false) AS suggested) v
      WHERE (v.suggested OR a.id IS NOT NULL) AND EXISTS (
          SELECT FROM wanted t
          WHERE t.pos=s.pos AND (s.level=t.level
          OR (s.unchanged AND NOT v.suggested AND a.definition=ANY($2))))")
       .persistent(false).bind(batch).bind(curriculum::simple_labels()).execute(&mut **tx).await.map_err(AppError::internal)?;
    extend_contextual(tx, batch).await?;
    sqlx::query("SELECT set_config('enable_nestloop',$1,true)")
        .bind(nested)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    grammar::extend(tx, batch).await?;
    groups::partition(tx, batch).await?;
    sqlx::query("UPDATE recognition.batches SET pool_ready=true WHERE id=$1")
        .bind(batch)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(false)
}

// Recover exact published readings when protected words are absent from
// the batch. They remain private proposals, never an independent gloss.
async fn extend_contextual(tx: &mut Tx<'_>, batch: Uuid) -> Result<(), AppError> {
    let extra: Vec<DbJson<Term>> = sqlx::query_scalar(
        "WITH wanted AS MATERIALIZED (
          SELECT DISTINCT t.pos,unnest(public.cefr_levels_through(t.level)) AS level
          FROM recognition.items i JOIN recognition.batches b ON b.id=i.batch_id
          JOIN recognition.sources t ON t.id=i.source_id WHERE b.gap_only AND b.id=$1),
        published AS MATERIALIZED (
          SELECT id,material,pos,level FROM recognition.current_sources
          WHERE unchanged AND pos IN ('noun','adjective','verb','adverb','numeral'))
       SELECT s.material FROM published s JOIN wanted USING(pos,level)
       WHERE NOT EXISTS(SELECT FROM recognition.pool p WHERE p.batch_id=$1 AND p.source_id=s.id)",
    )
    .bind(batch)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut ids = Vec::new();
    let mut labels = Vec::new();
    for DbJson(t) in extra {
        if let Some(label) = material::contextual_label(&t) {
            ids.push(t.id);
            labels.push(label);
        }
    }
    if !ids.is_empty() {
        sqlx::query(
            "INSERT INTO recognition.pool(batch_id,source_id,definition,topic,suggested)
            SELECT $1,id,label,'',true FROM unnest($2::uuid[],$3::text[]) AS p(id,label)
            ON CONFLICT DO NOTHING",
        )
        .bind(batch)
        .bind(ids)
        .bind(labels)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    Ok(())
}

pub(super) async fn ranked(
    conn: &mut sqlx::PgConnection,
    batch: Uuid,
    t: &Term,
    profile: &Profile,
    search: &str,
) -> Result<Vec<Term>, AppError> {
    let neighbors = profile
        .neighbors
        .iter()
        .map(|s| s.to_lowercase())
        .collect::<Vec<_>>();
    let frames = material::frame_words(t);
    let trusted:Vec<Uuid>=sqlx::query_scalar(
      "SELECT peer_id FROM recognition.confirmed_relations WHERE source_id=$1 AND label=$2
       UNION SELECT source_id FROM recognition.confirmed_relations WHERE peer_id=$1 AND peer_label=$2")
        .bind(t.id).bind(&t.default_label).fetch_all(&mut *conn).await.map_err(AppError::internal)?;
    // Use a reverse link only as a ranking hint. Both exact short labels
    // must still be present and both publications must still be current.
    let screened:Vec<Uuid>=sqlx::query_scalar(
       "SELECT e.peer FROM (
          SELECT peer_id AS peer,peer_label AS gloss FROM recognition.screened_relations WHERE source_id=$1 AND label=$2
          UNION SELECT source_id,label FROM recognition.screened_relations WHERE peer_id=$1 AND peer_label=$2
        ) e JOIN recognition.pool p ON p.batch_id=$3 AND p.source_id=e.peer AND p.definition=e.gloss")
        .bind(t.id).bind(&t.default_label).bind(batch)
        .fetch_all(&mut *conn).await.map_err(AppError::internal)?;
    let previous: Vec<String> = sqlx::query_scalar(
        "SELECT jsonb_array_elements_text(baseline->'previous') FROM recognition.items
        WHERE batch_id=$1 AND source_id=$2 AND baseline IS NOT NULL",
    )
    .bind(batch)
    .bind(t.id)
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    let rows: Vec<DbJson<Term>> = sqlx::query_scalar(
        "SELECT material FROM recognition.pool_sources p
        WHERE batch_id=$1 AND pos=$2 AND (level=ANY(public.cefr_levels_through($3))
             OR (NOT p.suggested AND definition=ANY($15) AND definition=ANY($16))) AND entry_id<>$4
          AND ($10='' OR strpos(lower(p.word),lower($10))>0 OR strpos(p.definition,$10)>0
             OR strpos(lower(p.material->>'british_word'),lower($10))>0)
        ORDER BY ($12 AND lower(word)=ANY($5)) DESC,(p.id=ANY($11)) DESC,(p.id=ANY($13)) DESC,(definition=ANY($15)) DESC, (level=ANY(public.cefr_levels_through($3))) DESC,(word=ANY($14)) DESC,(lower(word)=ANY($5)) DESC,(lower(word)=ANY($7)) DESC,(topic=$6 AND topic<>'') DESC, (level=$3) DESC,abs(char_length(definition)-$8),
                 md5(word || $9),id LIMIT 180",
    )
    .bind(batch)
    .bind(&t.pos)
    .bind(&t.level)
    .bind(t.entry_id)
    .bind(neighbors)
    .bind(&profile.topic)
    .bind(frames)
    .bind(profile.short_definition.chars().count() as i32)
    .bind(&t.word)
    .bind(search)
    .bind(&trusted)
    .bind(profile.role_only)
    .bind(screened)
    .bind(previous)
    .bind(curriculum::preferred(t))
    .bind(curriculum::simple_labels())
    .fetch_all(conn)
    .await
    .map_err(AppError::internal)?;
    Ok(select_peers(
        t,
        rows.into_iter().map(|v| v.0).collect(),
        profile.role_only,
        &trusted,
    ))
}

// Evaluate each sense before spelling deduplication. Preserve confirmed and
// specialist matches, then prefer exact teaching axes over mere word hints.
fn select_peers(t: &Term, mut rows: Vec<Term>, specialist: bool, trusted: &[Uuid]) -> Vec<Term> {
    if !specialist {
        rows.sort_by_cached_key(|p| (!trusted.contains(&p.id), !curriculum::affinity(t, p)));
    }
    let mut used = HashSet::new();
    let mut result: Vec<Term> = vec![];
    for v in rows {
        if t.options_allowed(&v) && result.iter().all(|p| p.distinct(&v)) && used.insert(v.entry_id)
        {
            result.push(v);
            if result.len() == 36 {
                break;
            }
        }
    }
    result
}

pub(super) async fn check_collision(
    tx: &mut Tx<'_>,
    term: &Term,
    d: &Proposal,
) -> Result<bool, AppError> {
    if d.us_sentence.is_empty() || d.gb_sentence.is_empty() {
        return Ok(false);
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("recognition-sense:{}", term.word.to_lowercase()))
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM recognition.items i JOIN recognition.current_sources s ON s.id=i.source_id
   WHERE s.id<>$1 AND i.status IN ('approved','review') AND (i.status='approved' OR cardinality(i.issues)=0)
   AND (lower(s.word)=lower($2) OR lower(s.material->>'british_word')=lower($3))
   AND (lower(i.draft->>'us_sentence')=lower($4) OR lower(i.draft->>'gb_sentence')=lower($5)))")
   .bind(term.id).bind(&term.word).bind(&term.british_word).bind(&d.us_sentence).bind(&d.gb_sentence)
   .fetch_one(&mut **tx).await.map_err(AppError::internal)
}

/// Invert a previously approved comparison only if this exact sense was a peer.
/// A withdrawn publication, changing a gloss, or losing any member removes the hint.
pub(super) async fn patterns(
    conn: &mut sqlx::PgConnection,
    t: &Term,
    peers: &[Term],
) -> Result<Vec<Value>, AppError> {
    let rows: Vec<(String, String, Uuid, DbJson<Proposal>)> = sqlx::query_as(
        "SELECT s.word,s.material->>'british_word',s.id,l.draft FROM recognition.live l
       JOIN recognition.items i ON i.id=l.id JOIN recognition.sources s ON s.id=l.source_id
       WHERE EXISTS(SELECT FROM recognition.confirmed_relations link WHERE link.item_id=i.id AND link.peer_id=$1) AND s.pos=$2 AND s.level=ANY(public.cefr_levels_through($3))
       ORDER BY i.updated_at DESC,i.id LIMIT 12",
    )
    .bind(t.id)
    .bind(&t.pos)
    .bind(&t.level)
    .fetch_all(conn)
    .await
    .map_err(AppError::internal)?;
    let mut patterns = vec![];
    for (w, uk, id, d) in rows {
        if let Some(p) = rotate(t, peers, &w, &uk, id, &d)
            && !patterns.contains(&p)
        {
            patterns.push(p);
        }
        if patterns.len() == 2 {
            break;
        }
    }
    for (frame, choices) in material::templates(t, peers) {
        let seed = json!({"frame":frame.replace("{word}","____"),"choices":choices});
        if !patterns.contains(&seed) {
            patterns.push(seed);
        }
    }
    patterns.truncate(4);
    Ok(patterns)
}

fn rotate(
    t: &Term,
    peers: &[Term],
    us: &str,
    uk: &str,
    source: Uuid,
    d: &Proposal,
) -> Option<Value> {
    if !d
        .distractors
        .iter()
        .any(|v| v.id == t.id && v.definition == t.default_label)
    {
        return None;
    }
    let mask = |text: &str, word: &str| -> Option<String> {
        if !material::locate(text, word) {
            return None;
        }
        let pattern = regex::Regex::new(&format!(r"(?i)\b{}\b", regex::escape(word))).ok()?;
        Some(pattern.replace(text, "____").into_owned())
    };
    let sentence = mask(&d.us_sentence, us)?;
    if sentence != mask(&d.gb_sentence, uk)? {
        return None;
    }
    let index = |id: Uuid, label: &str| {
        peers
            .iter()
            .position(|v| v.id == id && v.default_label == label)
            .map(|i| i + 1)
    };
    let mut selected = vec![index(source, &d.short_definition)?];
    for v in &d.distractors {
        if v.id != t.id {
            selected.push(index(v.id, &v.definition)?);
        }
    }
    (selected.len() == 3).then(|| json!({"frame":sentence,"choices":selected}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn term(word: &str, label: &str) -> Term {
        Term {
            id: Uuid::now_v7(),
            entry_id: Uuid::now_v7(),
            meaning_id: Uuid::now_v7(),
            publication_id: Uuid::now_v7(),
            entry_level: "A1".into(),
            level: "A1".into(),
            pos: "noun".into(),
            word: word.into(),
            british_word: word.into(),
            definitions: vec![label.into()],
            english: vec![],
            equivalents: vec![],
            other_meanings: vec![],
            examples: vec![],
            context_only: false,
            default_label: label.into(),
            category: String::new(),
            conflicts: vec![],
        }
    }
    #[test]
    fn curated_peers_require_a_supported_parallel_sense() {
        let target = term("guitar", "吉他");
        let mut peer = term("harmonica", "口琴");
        peer.level = "B2".into();
        assert!(target.options_allowed(&peer));
        assert!(!term("headache", "头痛").options_allowed(&peer));
        let mut ball = term("volleyball", "排球");
        ball.definitions = vec!["排球（球）".into()];
        ball.other_meanings = vec!["排球运动".into()];
        let sport = term("baseball", "棒球运动");
        let group = curriculum::project(
            &sport,
            &[ball, term("tennis", "网球"), term("soccer", "足球")],
        );
        let peers = &group["groups"][0]["peers"];
        assert_eq!(peers, &json!([2, 3]));
    }
    #[test]
    fn ball_and_activity_must_not_be_the_only_hierarchy_exclusion() {
        let mut ball = term("volleyball", "排球");
        ball.definitions = vec!["排球（球）".into()];
        ball.equivalents = vec!["排球".into()];
        let mut sport = term("baseball", "棒球运动");
        sport.definitions = vec!["棒球运动".into()];
        let tennis = term("tennis", "网球");
        assert!(!ball.options_allowed(&sport));
        assert!(!sport.options_allowed(&ball));
        assert!(
            curriculum::project(&ball, &[sport.clone(), tennis.clone()])["groups"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(select_peers(&ball, vec![sport.clone(), tennis], false, &[]).is_empty());
        ball.level = "B2".into();
        assert!(!sport.options_allowed(&ball));
        assert!(!curriculum::simple_peer(&sport, &ball));
    }
    #[test]
    fn new_teaching_axes_exclude_broader_labels_but_allow_siblings() {
        for (parent, child) in [
            ("疼痛", "牙痛"),
            ("疼痛", "头痛"),
            ("疼痛", "背痛"),
            ("时钟", "闹钟"),
            ("电话", "手机"),
            ("蔬菜", "豌豆"),
            ("牛肉", "牛排"),
        ] {
            let mut topic = term("target", parent);
            topic.definitions = vec![parent.into()];
            let mut detail = term("peer", child);
            detail.definitions = vec![child.into()];
            assert!(!detail.options_allowed(&topic), "{parent}/{child}");
            detail.level = "B2".into();
            assert!(!topic.options_allowed(&detail), "{parent}/{child}");
        }
        let mut specific = term("toothache", "牙痛");
        specific.level = "B2".into();
        assert!(term("headache", "头痛").options_allowed(&specific));
    }
    #[test]
    fn prefers_parallel_published_sense_before_spelling_dedup() {
        let mut driver = term("coach", "长途汽车");
        let person = term("coach", "教练");
        driver.entry_id = person.entry_id;
        let peers = select_peers(&term("taxi", "出租车"), vec![person, driver], false, &[]);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].default_label, "长途汽车");
    }
    #[test]
    fn body_parts_and_overlapping_translations_are_not_competitors() {
        assert!(!term("knee", "膝盖").options_allowed(&term("leg", "腿")));
        assert!(term("knee", "膝盖").options_allowed(&term("ear", "耳朵")));
        assert!(!term("yeah", "嗯").options_allowed(&term("alright", "行")));
    }
    #[test]
    fn higher_english_levels_are_only_eligible_for_curated_parallel_chinese() {
        let t = term("teacher", "老师");
        let mut peer = term("lawyer", "律师");
        peer.level = "B2".into();
        assert!(t.options_allowed(&peer));
        peer.default_label = "律师助理".into();
        assert!(!t.options_allowed(&peer));
        peer.default_label = "苹果".into();
        assert!(!t.options_allowed(&peer));
        peer.default_label = "律师".into();
        peer.context_only = true;
        assert!(!t.options_allowed(&peer));
        peer.context_only = false;
        peer.pos = "verb".into();
        assert!(!t.options_allowed(&peer));
        peer.pos = "noun".into();
        peer.level = "unknown".into();
        assert!(!t.options_allowed(&peer));
    }
    #[test]
    fn rotation_requires_every_exact_member_and_both_regional_contexts() {
        let target = term("coach", "教练");
        let peers = vec![
            term("teacher", "老师"),
            term("principal", "校长"),
            term("student", "学生"),
        ];
        let mut approved = Proposal {
            short_definition: "校长".into(),
            distractors: vec![target.peer(), peers[2].peer(), peers[0].peer()],
            us_sentence: "The principal read the list.".into(),
            gb_sentence: "The principal read the list.".into(),
            ..Default::default()
        };
        let inverted = |p: &Proposal, candidates: &[Term]| {
            rotate(
                &target,
                candidates,
                "principal",
                "principal",
                peers[1].id,
                p,
            )
        };
        assert_eq!(
            inverted(&approved, &peers),
            Some(json!({"frame":"The ____ read the list.","choices":[2,3,1]}))
        );
        assert!(inverted(&approved, &peers[1..]).is_none());
        let mut changed = peers.clone();
        changed[0].id = Uuid::now_v7();
        assert!(inverted(&approved, &changed).is_none());
        approved.distractors[0].definition = "长途客车".into();
        assert!(inverted(&approved, &peers).is_none());
        approved.distractors[0] = target.peer();
        approved.gb_sentence = "The principal wrote a note.".into();
        assert!(inverted(&approved, &peers).is_none());
    }

    #[test]
    fn curated_slots_never_mix_identity_and_vehicle_senses() {
        let school = term("principal", "校长");
        let peers = vec![
            term("coach", "长途客车"),
            term("teacher", "老师"),
            term("student", "学生"),
            term("pupil", "小学生"),
        ];
        let templates = material::templates(&school, &peers);
        assert!(!templates.is_empty());
        assert!(templates.iter().all(|(_, indices)| !indices.contains(&1)));
        let mut matched = peers.clone();
        matched[0] = term("coach", "教练");
        assert!(!material::templates(&school, &matched[..3]).is_empty());
        assert!(material::templates(&school, &peers[..3]).is_empty());
    }
}
