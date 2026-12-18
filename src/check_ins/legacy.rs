//! Old spelling tasks predate cycles. Their source lists alone do not tell
//! whether the learner has enough eligible senses to start the daily batch.
use crate::{
    error::AppError,
    learning_tasks::{
        dto::LearningContext,
        question::build_candidates,
        repository::{SourceAccess, sources_for_owner},
    },
};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) fn entries(
    access: &SourceAccess,
    context: &LearningContext,
) -> Result<Vec<Uuid>, AppError> {
    let sources = access.learning_sources(&context.english_variant)?;
    let candidates = build_candidates(&sources, context)?;
    Ok(candidates
        .candidates
        .into_iter()
        .filter_map(|c| c.entry_id)
        .collect())
}

/// Bounded, idempotent upgrade for live assignments created by earlier servers.
/// Never open a run, generate questions or credit an answer during an upgrade.
pub async fn backfill_legacy(pool: &PgPool) -> Result<(), AppError> {
    #[derive(sqlx::FromRow)]
    struct Legacy {
        id: Uuid,
        user_id: Uuid,
        wordlist_ids: Vec<Uuid>,
        cefr_level: String,
        english_variant: String,
    }
    loop {
        let mut tx = pool.begin().await.map_err(AppError::internal)?;
        let row:Option<Legacy>=sqlx::query_as(
            "SELECT t.id,t.user_id,t.wordlist_ids,p.cefr_level,p.english_variant
             FROM learning_tasks t JOIN student_profiles p ON p.user_id=t.user_id
             WHERE t.generation_policy='legacy_v1' AND t.task_type='daily'
               AND t.state='active' AND t.legacy_daily_entries IS NULL
               AND (t.ends_at IS NULL OR t.ends_at>clock_timestamp())
               AND p.cefr_level IS NOT NULL AND p.english_variant IS NOT NULL
               AND NOT EXISTS(SELECT FROM private_practice.grants WHERE wordlist_id=ANY(t.wordlist_ids))
             ORDER BY t.id LIMIT 1 FOR UPDATE OF t")
            .fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        let Some(row) = row else { return Ok(()) };
        let context = LearningContext {
            cefr_level: row.cefr_level,
            english_variant: row.english_variant,
        };
        let result = sources_for_owner(&mut tx, row.user_id, &row.wordlist_ids)
            .await
            .and_then(|access| entries(&access, &context));
        let ids = match result {
            Ok(ids) => ids,
            // A list which outgrew the existing practice limits cannot start.
            Err(e) if e.status_code().is_client_error() => Vec::new(),
            Err(e) => return Err(e),
        };
        sqlx::query("UPDATE learning_tasks SET legacy_daily_entries=$2 WHERE id=$1")
            .bind(row.id)
            .bind(ids)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        tx.commit().await.map_err(AppError::internal)?;
    }
}

/// Legacy runs draw from the current list on each start. Refresh the supply
/// once per distinct learner profile, without locking borrowers or their tasks
/// while the editor holds the wordlist lock.
pub(crate) async fn list_changed(
    tx: &mut crate::learning_tasks::repository::Tx<'_>,
    owner: Uuid,
    list: Uuid,
) -> Result<(), AppError> {
    let profiles:Vec<(String,String)>=sqlx::query_as(
        "SELECT DISTINCT p.cefr_level,p.english_variant FROM learning_tasks t
         JOIN student_profiles p ON p.user_id=t.user_id
         WHERE t.state='active' AND t.task_type='daily' AND t.generation_policy='legacy_v1'
           AND t.wordlist_ids @> ARRAY[$1::uuid] AND (t.ends_at IS NULL OR t.ends_at>clock_timestamp())
           AND p.cefr_level IS NOT NULL AND p.english_variant IS NOT NULL")
        .bind(list).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    sqlx::query("DELETE FROM check_in_list_supply WHERE wordlist_id=$1")
        .bind(list)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    if profiles.is_empty() {
        return Ok(());
    }
    let access = match sources_for_owner(tx, owner, &[list]).await {
        Ok(access) => access,
        Err(e) if e.status_code().is_client_error() => return Ok(()),
        Err(e) => return Err(e),
    };
    for (cefr_level, english_variant) in profiles {
        let context = LearningContext {
            cefr_level,
            english_variant,
        };
        let ids = entries(&access, &context)?;
        sqlx::query("INSERT INTO check_in_list_supply(wordlist_id,cefr_level,english_variant,entries) VALUES($1,$2,$3,$4)")
            .bind(list).bind(&context.cefr_level).bind(&context.english_variant).bind(ids)
            .execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    Ok(())
}
