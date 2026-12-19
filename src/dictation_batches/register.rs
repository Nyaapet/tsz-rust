use super::*;

macro_rules! pending_items {
    () => {
        concat!(
            "WITH pending AS (",
            include_str!("register_scope.sql"),
            ") ",
        )
    };
}

/// Serialize against publication and verify exact source and material identity.
/// Entries with a committed per-entry receipt are outside the final write set.
async fn register(tx: &mut Tx<'_>, batch: Uuid, entry: Option<Uuid>) -> Result<i64> {
    sqlx::query(concat!(
        pending_items!(),
        "SELECT id FROM lexicon_next.entries
         WHERE id IN (SELECT entry_id FROM pending) ORDER BY id FOR NO KEY UPDATE",
    ))
    .bind(batch)
    .bind(entry)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let total: i64 = sqlx::query_scalar(concat!(pending_items!(), "SELECT count(*) FROM pending",))
        .bind(batch)
        .bind(entry)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query(concat!(
        pending_items!(),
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
        pending_items!(),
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
    if (entry.is_some() && total == 0) || matched != total {
        return Err(conflict(
            "材料已停用、重复或发布与音频来源已变化，登记已回滚",
        ));
    }
    Ok(total)
}

pub(super) async fn import(tx: &mut Tx<'_>, batch: Uuid) -> Result<()> {
    let total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM dictation_batch_items WHERE batch_id=$1")
            .bind(batch)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    if total == 0 {
        return Err(conflict("批次没有可登记材料"));
    }
    let added = register(tx, batch, None).await?;
    event(tx, batch, "imported", json!({"count":total,"added":added})).await
}

pub(super) async fn import_entry(
    tx: &mut Tx<'_>,
    batch: Uuid,
    entry: Uuid,
    publication: Uuid,
) -> Result<()> {
    let count = register(tx, batch, Some(entry)).await?;
    // This receipt and its materials commit together. A later version of this
    // entry cannot prevent unrelated outstanding entries from finishing.
    event(
        tx,
        batch,
        "imported_entry",
        json!({"entry": entry, "publication": publication, "count": count}),
    )
    .await
}
