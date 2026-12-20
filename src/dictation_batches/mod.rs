//! One approval grants one server-side job. No session credentials are persisted.
mod audio;
mod bulk;
mod offline;
pub use offline::{MAX_OFFLINE_MANIFEST_BYTES, run_offline_review};
mod plan;
mod register;
mod worker;
pub use worker::run_once;
pub(crate) use worker::run_worker;
mod control;
pub mod handler;
pub mod model;
use crate::{
    admin::permissions,
    error::{AppError, ErrorCode},
    state::AppState,
};
use model::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;
type Tx<'a> = Transaction<'a, Postgres>;
type Result<T> = std::result::Result<T, AppError>;

fn conflict(message: &str) -> AppError {
    AppError::conflict(ErrorCode::RevisionConflict, None, message.to_owned())
}
fn invalid() -> AppError {
    AppError::bad_request(
        ErrorCode::InvalidRequestBody,
        "请检查补音材料、编号、口音及答案",
    )
}
fn missing() -> AppError {
    AppError::not_found("补音批次不存在")
}
fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
async fn event(tx: &mut Tx<'_>, id: Uuid, kind: &str, detail: Value) -> Result<()> {
    sqlx::query("INSERT INTO dictation_batch_events(batch_id,kind,detail) VALUES ($1,$2,$3)")
        .bind(id)
        .bind(kind)
        .bind(detail)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}
async fn authority(tx: &mut Tx<'_>, actor: Uuid) -> Result<(i64, i64)> {
    let permissions = permissions::lock(tx, actor).await?;
    permissions.require_super_admin()?;
    let security = sqlx::query_scalar("SELECT security_version FROM admins WHERE id=$1")
        .bind(actor)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok((security, permissions.permission_version))
}

async fn authorize_work(
    tx: &mut Tx<'_>,
    id: Uuid,
    actor: Uuid,
    phase: DictationBatchState,
) -> Result<i64> {
    let (security, version) = authority(tx, actor).await?;
    let valid:bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT
         FROM dictation_batches b
         JOIN dictation_batch_authorizations a ON a.batch_id=b.id AND a.id=b.authorization_id
         WHERE b.id=$1 AND b.actor_id=$2 AND a.actor_id=$2 AND a.security_version=$3 AND
             a.permission_version=$4 AND b.state=$5
         AND a.manifest_hash=b.manifest_hash AND a.max_characters=b.max_characters AND a.revoked_at IS
             NULL AND a.expires_at>clock_timestamp())",
    )
    .bind(id)
    .bind(actor)
    .bind(security)
    .bind(version)
    .bind(phase)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if !valid {
        return Err(conflict("授权已失效，请检查批次与管理员权限"));
    }
    Ok(security)
}
