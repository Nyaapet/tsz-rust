use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use tsz_rust::platform::storage::{ObjectContentType, ObjectKey, ObjectStore, PutOptions};
use tsz_rust::{auth::extract::AuthUser, state::AppState};
use uuid::Uuid;

pub async fn request(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    versioned(state, auth, method, path, body, "v1").await
}

pub async fn versioned(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
    version: &str,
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
                .header("x-tsz-class-task-types", version)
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
    create_assignment(state, auth, lists, types, None).await
}

pub async fn assignment_v2(
    state: &AppState,
    auth: &AuthUser,
    lists: &[Value],
    types: &[&str],
    minimum: Value,
) -> (String, String) {
    create_assignment(state, auth, lists, types, Some(minimum)).await
}

async fn create_assignment(
    state: &AppState,
    auth: &AuthUser,
    lists: &[Value],
    types: &[&str],
    minimum: Option<Value>,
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
    let version = if let Some(minimum) = minimum {
        input["mode"] = json!("confirm");
        input["member_ids"] = json!([]);
        input["target_type"] = json!("classes");
        input["minimum_counts"] = minimum;
        "v2"
    } else {
        "v1"
    };
    let (status, shown) = versioned(
        state,
        auth,
        "POST",
        "/api/v1/teacher/tasks/preview",
        input.clone(),
        version,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    if version == "v2" {
        assert_eq!(shown["can_publish"], true, "{shown}");
        input.as_object_mut().unwrap().remove("mode");
        input["confirmed_private_class_ids"] = shown["required_private_class_ids"].clone();
        input["confirm_partial"] = json!(false);
    } else {
        assert_eq!(shown["missing_question_types"], json!([]), "{shown}");
    }
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["fingerprint"] = shown["fingerprint"].clone();
    let (status, published) =
        versioned(state, auth, "POST", "/api/v1/teacher/tasks", input, version).await;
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

pub async fn with_demo(
    pool: &PgPool,
    store: &dyn ObjectStore,
    entry: Uuid,
    locale: &str,
    side: &str,
) -> String {
    with_demo_draft(pool, store, entry, locale, side, |_| {}).await
}

pub async fn with_demo_draft(
    pool: &PgPool,
    store: &dyn ObjectStore,
    entry: Uuid,
    locale: &str,
    side: &str,
    edit: impl FnOnce(&mut Value),
) -> String {
    let mut tx = pool.begin().await.unwrap();
    let mut snapshot: Value = sqlx::query_scalar(
        "SELECT snapshot FROM lexicon_next.dictionary_publications WHERE entry_id=$1",
    )
    .bind(entry)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let (revision, lifecycle, actor): (i64,i64,Uuid) = sqlx::query_as(
        "UPDATE lexicon_next.entries SET revision=revision+1,lifecycle_revision=lifecycle_revision+1 WHERE id=$1 RETURNING revision,lifecycle_revision,owner_id",
    ).bind(entry).fetch_one(&mut *tx).await.unwrap();
    let asset = Uuid::now_v7();
    let key = format!("fixtures/{asset}.mp3");
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,$3,'female','fixture.mp3',$4)")
        .bind(asset).bind(&key).bind(locale).bind(actor).execute(&mut *tx).await.unwrap();
    edit(&mut snapshot["draft"]);
    snapshot["draft"]["form_editor"]["contents"][0]["regional_variants"][side]["pronunciations"]
        [0]["audio_assets"] = json!([{
        "id":asset,"locale":locale,"gender":"female","content_type":"audio/mpeg","size_bytes":3,
        "duration_ms":null,"original_name":"fixture.mp3","created_at":"2026-11-01T00:00:00Z"
    }]);
    sqlx::query("INSERT INTO lexicon_next.draft_revisions(entry_id,revision,actor_id,document) VALUES($1,$2,$3,$4)")
        .bind(entry).bind(revision).bind(actor).bind(&snapshot["draft"]).execute(&mut *tx).await.unwrap();
    let publication = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon_next.publications(id,entry_id,revision,lifecycle_revision,published_by_admin_id,snapshot) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(publication).bind(entry).bind(revision).bind(lifecycle).bind(actor).bind(&snapshot).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon_next.publication_audio_references(publication_id,asset_id,resource_id) VALUES($1,$2,$3)")
        .bind(publication).bind(asset).bind(entry).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    store
        .put(
            &ObjectKey::parse(key.clone()).unwrap(),
            vec![1, 2, 3],
            PutOptions::new(Some(ObjectContentType::parse("audio/mpeg").unwrap())),
        )
        .await
        .unwrap();
    key
}
