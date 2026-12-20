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
pub(super) fn upgrade() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "请更新客户端后查看此作业",
    )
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

pub(super) async fn task_list_snapshot(pool: &sqlx::PgPool) -> Result<Tx<'_>> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(AppError::internal)
}

pub(super) async fn teacher_list_snapshot(
    pool: &sqlx::PgPool,
    owner: Uuid,
    class: Option<Uuid>,
) -> Result<Tx<'_>> {
    let mut tx = task_list_snapshot(pool).await?;
    // This request only reads; row locks in a repeatable-read transaction
    // can fail if a class is edited after our snapshot has started.
    let (verified, class_owned): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM teacher_profiles WHERE user_id=$1 AND verified),
                ($2::uuid IS NULL OR EXISTS(SELECT FROM teacher_classes
                    WHERE id=$2 AND teacher_id=$1))",
    )
    .bind(owner)
    .bind(class)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if !verified {
        return Err(AppError::forbidden(
            ErrorCode::Forbidden,
            "需要通过教师认证",
        ));
    }
    if !class_owned {
        return Err(missing());
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    #[sqlx::test]
    async fn task_list_snapshot_hides_completion_committed_between_reads(pool: PgPool) {
        sqlx::query("CREATE TABLE task_snapshot_fixture (status text NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO task_snapshot_fixture VALUES ('ready')")
            .execute(&pool)
            .await
            .unwrap();
        let mut tx = task_list_snapshot(&pool).await.unwrap();
        let read_only: String = sqlx::query_scalar("SHOW transaction_read_only")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(read_only, "on");
        let status = || sqlx::query_scalar::<_, String>("SELECT status FROM task_snapshot_fixture");
        assert_eq!(status().fetch_one(&mut *tx).await.unwrap(), "ready");
        sqlx::query("UPDATE task_snapshot_fixture SET status='completed'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(status().fetch_one(&mut *tx).await.unwrap(), "ready");
        tx.commit().await.unwrap();
        assert_eq!(status().fetch_one(&pool).await.unwrap(), "completed");
    }
}
