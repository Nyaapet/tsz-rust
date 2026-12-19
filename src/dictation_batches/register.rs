use super::*;

/// Serialize against publication and verify all exact sources again in the import transaction.
pub(super) async fn import(tx: &mut Tx<'_>, batch: Uuid) -> Result<()> {
    sqlx::query(
        "SELECT id
         FROM lexicon_next.entries
         WHERE id IN (SELECT entry_id FROM dictation_batch_items WHERE batch_id=$1)
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(batch)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM dictation_batch_items WHERE batch_id=$1")
            .bind(batch)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    let imported = sqlx::query(include_str!("register.sql"))
        .bind(batch)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    if total == 0 || imported.rows_affected() != total as u64 {
        return Err(conflict(
            "材料已停用、重复或发布与音频来源已变化，登记已回滚",
        ));
    }
    event(tx, batch, "imported", json!({"count":total})).await
}
