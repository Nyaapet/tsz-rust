use super::*;

/// Serialize against publication and validate exact rows, including a prior
/// per-entry import when automatic review and manual review share one batch.
async fn register(tx: &mut Tx<'_>, batch: Uuid, entry: Option<Uuid>) -> Result<i64> {
    sqlx::query(
        "SELECT id FROM lexicon_next.entries
         WHERE id IN (SELECT entry_id FROM dictation_batch_items
             WHERE batch_id=$1 AND ($2::uuid IS NULL OR entry_id=$2))
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(batch)
    .bind(entry)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dictation_batch_items
         WHERE batch_id=$1 AND ($2::uuid IS NULL OR entry_id=$2)",
    )
    .bind(batch)
    .bind(entry)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    sqlx::query(concat!(
        "INSERT INTO learning_dictation_materials
           (publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,asset_id) ",
        include_str!("register.sql"),
        " ON CONFLICT DO NOTHING",
    ))
    .bind(batch)
    .bind(entry)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let matched: i64 = sqlx::query_scalar(concat!(
        "SELECT count(*) FROM (",
        include_str!("register.sql"),
        ") e JOIN learning_dictation_materials m ON
           (e.publication_id,e.sense_id,e.sentence_id,e.accent,e.min_level,e.sentence,e.answer,e.asset_id)
           =(m.publication_id,m.sense_id,m.sentence_id,m.accent,m.min_level,m.sentence,m.answer,m.asset_id)
         WHERE m.enabled",
    ))
        .bind(batch)
        .bind(entry)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    if total == 0 || matched != total {
        return Err(conflict(
            "材料已停用、重复或发布与音频来源已变化，登记已回滚",
        ));
    }
    Ok(total)
}

pub(super) async fn import(tx: &mut Tx<'_>, batch: Uuid) -> Result<()> {
    let total = register(tx, batch, None).await?;
    event(tx, batch, "imported", json!({"count":total})).await
}

pub(super) async fn import_entry(tx: &mut Tx<'_>, batch: Uuid, entry: Uuid) -> Result<()> {
    let count = register(tx, batch, Some(entry)).await?;
    event(
        tx,
        batch,
        "imported_entry",
        json!({"entry": entry, "count": count}),
    )
    .await
}
