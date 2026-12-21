//! Old spelling tasks have no cycle units. Eligibility is computed per
//! immutable publication, not per mutable list or per opening of the calendar.
use crate::{
    error::AppError,
    learning_tasks::{
        dto::LearningContext,
        question::{LearningSource, build_candidates},
        repository::Tx,
    },
    lexicon::published::CurrentPublication,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Publication {
    entry_id: Uuid,
    publication_id: Uuid,
    wordlist_archive_generation: i64,
    snapshot: serde_json::Value,
}

// Only the question count matters. A source's list membership does not affect
// the spelling selector. Its identity is checked by the live membership join.
fn supply(row: Publication) -> Result<serde_json::Value, AppError> {
    let doc = CurrentPublication {
        entry_id: row.entry_id,
        publication_id: row.publication_id,
        archive_generation: row.wordlist_archive_generation,
        snapshot: row.snapshot,
        is_next: true,
        teaching_eligible: true,
    };
    let mut counts = serde_json::Map::new();
    for dialect in ["BrE", "AmE"] {
        let source = LearningSource {
            wordlist_id: Uuid::nil(),
            membership_id: Uuid::nil(),
            revision: 0,
            public_generation: None,
            entry_id: doc.entry_id,
            archive_generation: doc.archive_generation,
            publication_id: doc.publication_id,
            content: doc.question_content(Some(dialect))?,
        };
        for level in crate::cefr::LEVELS {
            let context = LearningContext {
                cefr_level: level.into(),
                english_variant: dialect.into(),
            };
            let pool = build_candidates(std::slice::from_ref(&source), &context)?;
            counts.insert(format!("{level}/{dialect}"), pool.candidates.len().into());
        }
    }
    Ok(counts.into())
}

/// Called in the transaction which adds a legacy task, edits its list, or
/// publishes a new version. Never lock a student's account from a source edit.
pub(crate) async fn ensure_supply(tx: &mut Tx<'_>, lists: &[Uuid]) -> Result<(), AppError> {
    if lists.is_empty() {
        return Ok(());
    }
    let rows:Vec<Publication>=sqlx::query_as(
        "SELECT p.entry_id,p.publication_id,p.wordlist_archive_generation,p.snapshot
         FROM learning_source.current_publications p
         WHERE p.is_next AND p.teaching_eligible
           AND p.entry_id IN (SELECT i.entry_id FROM wordlist_items i WHERE i.wordlist_id=ANY($1))
           AND NOT EXISTS(SELECT FROM check_in_legacy_supply s WHERE s.publication_id=p.publication_id AND s.counts ?& ARRAY['Pre-A1/BrE','Pre-A1/AmE'])
         ORDER BY p.publication_id")
        .bind(lists).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row.publication_id;
        values.push(serde_json::json!({"id":id,"counts":supply(row)?}));
    }
    sqlx::query(
        "INSERT INTO check_in_legacy_supply SELECT id,counts
         FROM jsonb_to_recordset($1) AS x(id uuid,counts jsonb) ON CONFLICT (publication_id) DO UPDATE SET counts=excluded.counts",
    )
    .bind(sqlx::types::Json(values))
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

pub(crate) async fn list_changed(tx: &mut Tx<'_>, list: Uuid) -> Result<(), AppError> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM learning_tasks WHERE state='active' AND task_type='daily'
         AND generation_policy='legacy_v1' AND wordlist_ids @> ARRAY[$1::uuid]
         AND (ends_at IS NULL OR ends_at>clock_timestamp()))",
    )
    .bind(list)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if active {
        ensure_supply(tx, &[list]).await?;
    }
    Ok(())
}

pub(crate) async fn publication_changed(tx: &mut Tx<'_>, entry: Uuid) -> Result<(), AppError> {
    let lists:Vec<Uuid>=sqlx::query_scalar(
        "SELECT i.wordlist_id FROM wordlist_items i WHERE i.entry_id=$1
         AND EXISTS(SELECT FROM learning_tasks t WHERE t.state='active' AND t.task_type='daily'
                    AND t.generation_policy='legacy_v1' AND t.wordlist_ids @> ARRAY[i.wordlist_id])")
        .bind(entry).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    ensure_supply(tx, &lists).await
}

/// Fill the old assignments once before serving traffic, including those
/// never opened by the student. A restart resumes from the next pending row.
pub async fn backfill_legacy(pool: &PgPool) -> Result<(), AppError> {
    loop {
        let mut tx = pool.begin().await.map_err(AppError::internal)?;
        let row:Option<(Uuid,Vec<Uuid>)>=sqlx::query_as(
            "SELECT id,wordlist_ids FROM learning_tasks t
             WHERE generation_policy='legacy_v1' AND task_type='daily'
               AND state='active' AND NOT legacy_supply_ready
               AND (ends_at IS NULL OR ends_at>clock_timestamp())
               AND NOT EXISTS(SELECT FROM private_practice.grants WHERE wordlist_id=ANY(t.wordlist_ids))
             ORDER BY id LIMIT 1 FOR UPDATE")
            .fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        let Some((id, lists)) = row else {
            return Ok(());
        };
        ensure_supply(&mut tx, &lists).await?;
        sqlx::query("UPDATE learning_tasks SET legacy_supply_ready=true WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        tx.commit().await.map_err(AppError::internal)?;
    }
}
