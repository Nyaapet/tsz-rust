//! The retained student free-practice route remains independent from learning tasks.
mod account_deletion_support;
mod learning_tasks_support;
mod wordlists_support;

use account_deletion_support::call;
use sqlx::PgPool;

#[sqlx::test]
async fn free_practice_route_remains_available_without_learning_tasks(pool: PgPool) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let (status, body) = call(
        &state,
        &student,
        "POST",
        "/api/v1/me/free-practice",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body["question"].is_null(), "{body}");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_tasks WHERE user_id=$1")
            .bind(student.subject)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}
