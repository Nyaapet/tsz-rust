use super::*;
use crate::admin::AdminAuth;

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    state: DictationBatchState,
    authorization_id: Option<Uuid>,
    manifest_hash: Option<String>,
    quoted_characters: i64,
    total: i64,
    receipt: Option<String>,
}

pub(super) async fn plan(
    state: &AppState,
    auth: &AdminAuth,
    approval: Option<ApproveDictationBatch>,
) -> Result<DictationBulkPlan> {
    let scope = state.dictation_bulk_approval.as_ref().ok_or_else(missing)?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let versions = control::operator(&mut tx, auth).await?;
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM dictation_batches WHERE actor_id=$1 AND id=ANY($2)
         ORDER BY id FOR UPDATE",
    )
    .bind(auth.subject)
    .bind(&scope.batch_ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if locked != scope.batch_ids {
        return Err(missing());
    }
    // Read the receipt in a fresh statement after obtaining the locks. A
    // concurrent identical approval may have inserted it while we waited.
    let scope_hash = digest(
        &serde_json::to_vec(&(auth.subject, &scope.batch_ids, scope.max_characters))
            .map_err(AppError::internal)?,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT b.id,b.state,b.authorization_id,b.manifest_hash,b.quoted_characters,
           (SELECT count(*) FROM dictation_batch_items WHERE batch_id=b.id) AS total,
           (SELECT detail->>'manifest_hash' FROM dictation_batch_events
            WHERE batch_id=b.id AND kind='bulk_approved' AND detail->>'scope'=$3
            ORDER BY id LIMIT 1) AS receipt
         FROM dictation_batches b
         WHERE b.actor_id=$1 AND b.id=ANY($2)
         ORDER BY b.id",
    )
    .bind(auth.subject)
    .bind(&scope.batch_ids)
    .bind(&scope_hash)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if rows.len() != scope.batch_ids.len() {
        return Err(missing());
    }
    let batches = rows
        .iter()
        .map(|row| {
            // Allocate the same per-batch reserve shown by the individual dialog.
            let max_characters = row
                .quoted_characters
                .checked_mul(11)
                .and_then(|n| n.checked_add(9))
                .map(|n| n / 10)
                .filter(|&n| (1..=100_000_000).contains(&n))
                .ok_or_else(|| conflict("批次预算未就绪"))?;
            Ok(DictationBulkBatch {
                id: row.id,
                total: row.total,
                quoted_characters: row.quoted_characters,
                max_characters,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let max_characters = batches.iter().map(|b| b.max_characters).sum();
    if max_characters != scope.max_characters || rows.iter().any(|row| row.total <= 0) {
        return Err(conflict("所有批次的分配额度必须等于总字符上限"));
    }

    let receipt = rows.first().and_then(|r| r.receipt.as_deref());
    let consumed = receipt.is_some_and(|receipt| {
        rows.iter()
            .all(|row| row.receipt.as_deref() == Some(receipt))
    });
    let hash = if consumed {
        receipt.ok_or_else(invalid)?.to_owned()
    } else {
        if rows.iter().any(|row| {
            row.state != DictationBatchState::Ready
                || row.authorization_id.is_some()
                || row.receipt.is_some()
        }) {
            return Err(conflict("配置中的批次尚未全部就绪，或已经单独审批"));
        }
        let inputs = rows
            .iter()
            .zip(&batches)
            .map(|(row, b)| {
                Ok((
                    row.id,
                    row.manifest_hash.as_deref().ok_or_else(invalid)?,
                    b.max_characters,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        digest(
            &serde_json::to_vec(&(scope_hash.as_str(), versions, inputs))
                .map_err(AppError::internal)?,
        )
    };

    let mut approved = consumed;
    if let Some(input) = approval {
        if hash != input.manifest_hash || max_characters != input.max_characters {
            return Err(conflict("批量审批摘要或预算已变化，请刷新"));
        }
        if !consumed {
            let overlaps: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT FROM dictation_batch_items WHERE batch_id=ANY($1)
                    GROUP BY entry_id HAVING count(DISTINCT batch_id)>1
                    UNION ALL
                    SELECT FROM dictation_batch_items WHERE batch_id=ANY($1)
                    GROUP BY candidate->>'sentence_id',candidate->>'accent' HAVING count(*)>1
                )",
            )
            .bind(&scope.batch_ids)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            if overlaps {
                return Err(conflict("批次有重复录音目标或拆分了同一词条"));
            }
            // Recompute every pinned plan under the same locks before the first write.
            for row in &rows {
                let actual = control::manifest(&mut tx, row.id).await?;
                if Some(actual.0.as_str()) != row.manifest_hash.as_deref()
                    || actual.1 != row.quoted_characters
                {
                    return Err(conflict("批次预检快照已变化，请刷新"));
                }
            }
            for (row, batch) in rows.iter().zip(&batches) {
                let manifest = row.manifest_hash.as_deref().ok_or_else(invalid)?;
                let grant = control::grant(
                    &mut tx,
                    row.id,
                    auth.subject,
                    versions,
                    manifest,
                    batch.max_characters,
                )
                .await?;
                sqlx::query(
                    "UPDATE dictation_batches SET state='generating',error=NULL WHERE id=$1",
                )
                .bind(row.id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
                event(
                    &mut tx,
                    row.id,
                    "approved",
                    json!({
                        "grant": grant, "hash": manifest, "max_characters": batch.max_characters,
                    }),
                )
                .await?;
                event(&mut tx, row.id, "bulk_approved", json!({
                    "scope": scope_hash, "manifest_hash": hash, "grant": grant,
                    "max_characters": batch.max_characters, "total_max_characters": max_characters,
                })).await?;
            }
            approved = true;
        }
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(DictationBulkPlan {
        manifest_hash: hash,
        approved,
        total: batches.iter().map(|b| b.total).sum(),
        quoted_characters: batches.iter().map(|b| b.quoted_characters).sum(),
        max_characters,
        batches,
    })
}
