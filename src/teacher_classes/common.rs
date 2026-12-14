pub(super) use crate::learning_tasks::repository::Tx;
use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use uuid::Uuid;
pub(super) type Result<T> = std::result::Result<T, AppError>;
pub(super) fn missing() -> AppError {
    AppError::not_found("班级或任务不存在")
}
pub(super) fn invalid(msg: &str) -> AppError {
    AppError::unprocessable(ErrorCode::InvalidRequestBody, msg)
}
pub(super) fn changed() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "内容已变化，请刷新后重试",
    )
}

pub(super) async fn teacher(state: &AppState, owner: Uuid) -> Result<Tx<'_>> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    super::service::verify(&mut tx, owner).await?;
    Ok(tx)
}

// Lock classes in UUID order at publication. Admissions, removals and snapshot changes serialize here.
pub(super) async fn owned(tx: &mut Tx<'_>, owner: Uuid, id: Uuid, write: bool) -> Result<String> {
    let sql = if write {
        "SELECT name FROM teacher_classes WHERE id=$1 AND teacher_id=$2 FOR UPDATE"
    } else {
        "SELECT name FROM teacher_classes WHERE id=$1 AND teacher_id=$2 FOR SHARE"
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .bind(owner)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(missing)
}

pub(super) async fn student(state: &AppState, user: Uuid) -> Result<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM user_roles WHERE user_id=$1 AND role='student')",
    )
    .bind(user)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::internal)?;
    if !ok {
        return Err(AppError::forbidden(ErrorCode::Forbidden, "需要学生身份"));
    }
    Ok(())
}
pub(super) async fn today(tx: &mut Tx<'_>) -> Result<chrono::NaiveDate> {
    Ok(crate::learning_tasks::question::business_window(
        crate::learning_tasks::repository::now(tx).await?,
    )
    .0)
}
