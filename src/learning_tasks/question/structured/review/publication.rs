//! Bounded work from the publication transaction, before a student previews a list.
use super::*;
use crate::lexicon::published::{LearningSourceUse, read_learning_in};
use sqlx::{Acquire, PgPool};
use std::time::Duration;

pub(crate) async fn schedule(
    tx: &mut Tx<'_>,
    entry: Uuid,
    publication: Uuid,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO learning_source.multiselect_publish_preparations(publication_id,entry_id)
         SELECT $1,$2 WHERE EXISTS (
             SELECT 1 FROM learning_source.next_entries
             WHERE id=$2 AND current_publication_id=$1 AND teaching_eligible
         ) ON CONFLICT DO NOTHING",
    )
    .bind(publication)
    .bind(entry)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

pub async fn prepare_once(pool: &PgPool) -> Result<bool, AppError> {
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    let next: Option<(Uuid, Uuid)> = sqlx::query_as(
        "WITH pending AS (
            SELECT publication_id FROM learning_source.multiselect_publish_preparations
            WHERE available_at<=statement_timestamp()
            ORDER BY available_at,publication_id LIMIT 1 FOR UPDATE SKIP LOCKED
         )
         UPDATE learning_source.multiselect_publish_preparations q
         SET attempts=attempts+1,available_at=clock_timestamp()+interval '5 minutes'
         FROM pending WHERE q.publication_id=pending.publication_id
         RETURNING q.entry_id,q.publication_id",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let Some((entry, revision)) = next else {
        return Ok(false);
    };
    let mut preparation = tx.begin().await.map_err(AppError::internal)?;
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        prepare(&mut preparation, entry, revision),
    )
    .await;
    let succeeded = matches!(result, Ok(Ok(())));
    if succeeded {
        preparation.commit().await.map_err(AppError::internal)?;
    } else {
        preparation.rollback().await.map_err(AppError::internal)?;
        tracing::warn!(event = "multiselect_publication_preparation_deferred");
    }
    sqlx::query(
        "DELETE FROM learning_source.multiselect_publish_preparations
         WHERE publication_id=$1 AND ($2 OR attempts>=3)",
    )
    .bind(revision)
    .bind(succeeded)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(true)
}

async fn prepare(tx: &mut Tx<'_>, entry: Uuid, revision: Uuid) -> Result<(), AppError> {
    let publications = read_learning_in(tx, &[entry]).await?;
    if let Some(current) = publications
        .get(&entry)
        .filter(|p| p.publication_id == revision && LearningSourceUse::NewQuestion.accepts(p))
    {
        for profile in ["AmE", "BrE"] {
            let content = current.question_content(Some(profile))?;
            // Keep publishing cheap and skip expensive/irrelevant preparation.
            // The preview remains available for larger entries and other levels.
            let sense_count: usize = content
                .meanings
                .pos
                .iter()
                .map(|pos| pos.senses.len())
                .sum();
            let structure_count: usize = content
                .meanings
                .pos
                .iter()
                .map(|pos| pos.grammar_structures.len())
                .sum();
            if !(2..=8).contains(&sense_count) || !(1..=4).contains(&structure_count) {
                continue;
            }
            let scope = LearningSource {
                wordlist_id: Uuid::nil(),
                membership_id: Uuid::nil(),
                revision: 0,
                public_generation: None,
                entry_id: entry,
                publication_id: revision,
                archive_generation: current.archive_generation,
                content,
            };
            let context = LearningContext {
                cefr_level: "C2".into(),
                english_variant: profile.into(),
            };
            build_pool(tx, &[scope], &context, &[], false, true, true).await?;
        }
    }
    Ok(())
}
