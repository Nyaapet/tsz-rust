//! Directional evidence is versioned independently of candidate generation.
use super::*;

/// Must be called inside the same transaction as the item revision change.
/// SQL checks do not grant approval: only the reviewer can select credible indices.
pub(super) async fn record(
    tx: &mut Tx<'_>,
    item: Uuid,
    approved: Option<&[u8]>,
) -> Result<(), AppError> {
    let selected =
        approved.map(|indices| indices.iter().map(|n| i32::from(*n)).collect::<Vec<_>>());
    sqlx::query(
        "INSERT INTO recognition.distractor_relations
           (item_id,revision,source_id,peer_id,label,peer_label,kind,frame)
       SELECT i.id,i.revision,i.source_id,(x.p->>'id')::uuid,i.draft->>'short_definition',
           x.p->>'definition',CASE WHEN $2::int[] IS NULL THEN 'checked' ELSE 'confirmed' END,
           i.draft->>'us_sentence'
       FROM recognition.items i
       CROSS JOIN LATERAL jsonb_array_elements(i.draft->'distractors') WITH ORDINALITY x(p,n)
       WHERE i.id=$1 AND cardinality(i.issues)=0
         AND char_length(x.p->>'definition') BETWEEN 1 AND 12
          AND ((i.status='review' AND $2::int[] IS NULL)
          OR (i.status='approved' AND x.n-1=ANY($2))) ON CONFLICT DO NOTHING",
    )
    .bind(item)
    .bind(selected)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

// Only this single verdict permits keeping the stem. Any additional issue
// (including ambiguous answer, other meaning or spelling) forces normal planning.
const WEAK_ONLY: &str = "AI · 同一语境中能成立的有效干扰项不足两个";

/// Select a single starter meaning per missing word. An active attempt, manual
/// pending edit or valid question for ANY starter meaning protects that word.
/// This is also used with a caller-supplied allowlist; it never widens that scope.
pub(super) async fn enqueue_gaps(
    tx: &mut Tx<'_>,
    batch: Uuid,
    levels: &Option<Vec<String>>,
    input: &RecognitionCreate,
    actor: Uuid,
    all: bool,
) -> Result<u64, AppError> {
    let roles = if input.grammar_only {
        Some(grammar::catalog(tx).await?)
    } else {
        None
    };
    let scope = roles
        .as_ref()
        .map(|entries| entries.keys().copied().collect::<Vec<_>>());
    let ids:Vec<Uuid>=sqlx::query_scalar("WITH eligible AS (
    SELECT s.id,s.entry_id,
        row_number() OVER(PARTITION BY s.entry_id ORDER BY
          ($7 AND EXISTS(SELECT FROM recognition.items v WHERE v.source_id=s.id AND v.status='review' AND v.reviewer IS NULL AND v.issues=ARRAY[$8::text] AND v.profile IS NOT NULL)) DESC,
          ($7 AND EXISTS(SELECT FROM recognition.option_seeds h WHERE h.source_id=s.id)) DESC,
          (SELECT max(v.updated_at) FROM recognition.items v WHERE v.source_id=s.id) NULLS FIRST,
          (s.definition<>'' OR jsonb_array_length(s.material->'equivalents')>0) DESC,
          (SELECT m.n FROM lexicon_next.publications p
           CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'draft'->'senses') WITH ORDINALITY m(content,n)
           WHERE p.id=s.publication_id AND m.content->>'id'=s.meaning_id::text LIMIT 1),
          (s.material->>'category'<>'') DESC,
          NOT s.context_only DESC, jsonb_array_length(s.material->'examples') DESC,s.meaning_id) AS priority
    FROM recognition.current_sources s
    WHERE ($6::uuid[] IS NULL OR s.id=ANY($6)) AND s.unchanged AND s.level=s.entry_level AND ($1::text[] IS NULL OR s.level=ANY($1))
      AND ($2::uuid[] IS NULL OR s.entry_id=ANY($2)) AND ($3 OR s.owner_id=$4)
      AND NOT EXISTS(SELECT FROM recognition.live l WHERE l.entry_id=s.entry_id AND l.level=s.level)
      AND NOT EXISTS(SELECT FROM recognition.items i JOIN recognition.current_sources v ON i.source_id=v.id
         WHERE v.entry_id=s.entry_id AND v.level=v.entry_level AND
         (i.status IN ('queued','running','failed') OR (i.status='review' AND
           (i.reviewer IS NOT NULL OR (cardinality(i.issues)=0 AND NOT EXISTS(
              SELECT FROM unnest(i.peers) p WHERE NOT EXISTS(SELECT FROM recognition.current_sources c WHERE c.id=p)
           ))))))
   ) SELECT id FROM eligible WHERE priority=1 ORDER BY entry_id LIMIT $5")
   .bind(levels).bind(&input.entry_ids).bind(all).bind(actor).bind(input.limit).bind(&scope)
   .bind(input.use_ai && !input.grammar_only).bind(WEAK_ONLY)
   .fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    if ids.is_empty() {
        return Ok(0);
    }
    // Retire only the chosen unedited failed proposal, leave all other evidence intact.
    let n = sqlx::query(
        "WITH retired AS (
           UPDATE recognition.items SET status='replaced',revision=revision+1,updated_at=now()
           WHERE source_id=ANY($2) AND status='review' AND reviewer IS NULL
           RETURNING source_id,draft,issues,profile,peers,assembly,
             COALESCE(assembly IS NOT NULL AND baseline->>'us_sentence'=draft->>'us_sentence'
                AND baseline->>'gb_sentence'=draft->>'gb_sentence'
                AND baseline->>'short_definition'=draft->>'short_definition',false) AS reframe
         )
         INSERT INTO recognition.items(id,batch_id,source_id,status,profile,baseline)
         SELECT gen_random_uuid(),$1,s.id,'queued',
           CASE WHEN $3 AND NOT r.reframe AND r.issues=ARRAY[$4::text] AND cardinality(r.peers)=3
              AND r.profile->>'short_definition'=r.draft->>'short_definition'
              AND r.draft->>'us_sentence'<>'' AND r.draft->>'gb_sentence'<>''
              AND jsonb_array_length(r.draft->'distractors')=3
           THEN r.profile || jsonb_build_object('role_only',false,'anchor',
             jsonb_build_object('us_sentence',r.draft->>'us_sentence','gb_sentence',r.draft->>'gb_sentence',
                 'previous',jsonb_path_query_array(r.draft,'$.distractors[*].word')))
           WHEN $3 AND r.assembly IS NOT NULL AND cardinality(r.issues)>0
            AND r.profile->>'short_definition'=r.draft->>'short_definition'
            AND r.profile->>'short_definition'<>''
            AND COALESCE(r.profile->>'role_only','false')='false'
           THEN r.profile-'anchor' END,
         CASE WHEN $3 THEN
           CASE WHEN r.draft->>'us_sentence'<>'' AND r.draft->>'gb_sentence'<>'' AND
                jsonb_array_length(r.draft->'distractors')=3 AND cardinality(r.issues)>0
              THEN jsonb_build_object('reframe',r.reframe,'short_definition',r.draft->>'short_definition',
                 'us_sentence',r.draft->>'us_sentence','gb_sentence',r.draft->>'gb_sentence',
                 'previous',jsonb_path_query_array(r.draft,'$.distractors[*].word'),
                 'labels',jsonb_path_query_array(r.draft,'$.distractors[*].definition'))
           WHEN h.source_id IS NOT NULL THEN jsonb_build_object('short_definition',h.label,
                 'us_sentence',h.us_sentence,'gb_sentence',h.gb_sentence,
                 'previous',h.previous,'labels',h.labels)
           END END
         FROM unnest($2::uuid[]) AS s(id) LEFT JOIN retired r ON r.source_id=s.id
         LEFT JOIN recognition.option_seeds h ON h.source_id=s.id",
    )
    .bind(batch)
    .bind(&ids)
    .bind(input.use_ai && !input.grammar_only)
    .bind(WEAK_ONLY)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .rows_affected();
    if let Some(roles) = roles {
        for source in &ids {
            let profile = roles
                .get(source)
                .ok_or_else(|| conflict("语法词资料已变化"))?;
            sqlx::query(
                "UPDATE recognition.items SET profile=$3 WHERE batch_id=$1 AND source_id=$2",
            )
            .bind(batch)
            .bind(source)
            .bind(DbJson(profile))
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        }
    }
    Ok(n)
}
