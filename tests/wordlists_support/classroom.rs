use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use tsz_rust::{auth::extract::AuthUser, state::AppState};
use uuid::Uuid;

pub async fn request(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", 0)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-tsz-class-task-types", "v1")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub async fn assignment(
    state: &AppState,
    auth: &AuthUser,
    list: &Value,
    types: &[&str],
) -> (String, String) {
    assignment_from_lists(state, auth, std::slice::from_ref(list), types).await
}

pub async fn assignment_from_lists(
    state: &AppState,
    auth: &AuthUser,
    lists: &[Value],
    types: &[&str],
) -> (String, String) {
    let pool = &state.pool;
    let class = Uuid::now_v7();
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true) ON CONFLICT(user_id) DO UPDATE SET verified=true")
        .bind(auth.subject).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO teacher_classes(id,name,code,teacher_id) VALUES($1,'题型验收',upper(right($1::uuid::text,6)),$2)")
        .bind(class).bind(auth.subject).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())")
        .bind(class).bind(auth.subject).execute(pool).await.unwrap();
    let mut input = json!({"class_ids":[class],"wordlist_ids":lists,"name":"题型验收","kind":"longterm",
        "question_type":"configured","question_types":types,"daily_count":null,"start_date":null,"end_date":null});
    let (status, shown) = request(
        state,
        auth,
        "POST",
        "/api/v1/teacher/tasks/preview",
        input.clone(),
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["missing_question_types"], json!([]), "{shown}");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["fingerprint"] = shown["fingerprint"].clone();
    let (status, published) = request(state, auth, "POST", "/api/v1/teacher/tasks", input).await;
    assert_eq!(status, 201, "{published}");
    let id = published["id"].as_str().unwrap().to_owned();
    let work: Uuid =
        sqlx::query_scalar("SELECT id FROM class_works WHERE task_id=$1::uuid AND student_id=$2")
            .bind(&id)
            .bind(auth.subject)
            .fetch_one(pool)
            .await
            .unwrap();
    (id, format!("/api/v1/me/class-tasks/{work}"))
}
