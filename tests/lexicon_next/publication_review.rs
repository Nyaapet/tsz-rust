use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

#[derive(Default)]
struct Gate {
    entered: Notify,
    resume: Notify,
}

async fn semantic_state(
    pool: &PgPool,
    wrong_profile_on_first_call: bool,
    gate: Option<Arc<Gate>>,
) -> (AppState, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let mut state = strict(with_storage(pool).0);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let upstream = axum::Router::new().route(
        "/v2/lexicon/entry-assistant/direct/review-examples-v2",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let count = count.clone();
                let gate = gate.clone();
                async move {
                    let call = count.fetch_add(1, Ordering::SeqCst);
                    if call == 0
                        && let Some(gate) = gate
                    {
                        gate.entered.notify_one();
                        gate.resume.notified().await;
                    }
                    assert_eq!(headers["x-tsz-entry-assistant-profile"], "deepseek-api-v1");
                    assert_eq!(headers["x-tsz-review-batch"].as_bytes().len(), 64);
                    let profile = if call == 0 && wrong_profile_on_first_call {
                        "unexpected-profile"
                    } else {
                        "deepseek-api-v1"
                    };
                    let checks: Vec<_> = body["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|row| {
                            assert!(row.get("entry_id").is_none() && row.get("sense_id").is_none());
                            let verdict = if matches!(
                                row["content"]["translation"].as_str(),
                                Some("我们坐在河岸上。" | "我们在河岸边坐着。")
                            ) {
                                "consistent"
                            } else {
                                "mismatch"
                            };
                            json!({"review_key":row["review_key"],"state":"succeeded","verdict":verdict,"reported_model":"deepseek-flash","attempt_id":Uuid::now_v7()})
                        })
                        .collect();
                    (
                        [("x-tsz-entry-assistant-profile", profile)],
                        axum::Json(json!({"profile":"deepseek-api-v1","batch_key":if call == 0 && wrong_profile_on_first_call {"wrong-batch"} else {headers["x-tsz-review-batch"].to_str().unwrap()},"items":checks})),
                    )
                }
            },
        ),
    ).route("/v2/lexicon/entry-assistant/direct/review-status-v2", axum::routing::post(|| async {
        ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], axum::Json(json!({"items":[]})))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{addr}"),
        outbound_token: "model-review-local-fixture".repeat(2),
        client: reqwest::Client::new(),
    }));
    (state, calls, server)
}

async fn negotiated(
    state: &AppState,
    actor: Uuid,
    path: &str,
    poll_only: bool,
) -> (StatusCode, Value) {
    request(
        state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        &json!({"base_revision":3,"base_lifecycle_revision":1,"poll_only":poll_only}),
        &[("x-tsz-next-sentence-review-items", "v1")],
    )
    .await
}

async fn review_fixture(
    state: &AppState,
    pool: &PgPool,
    actor: Uuid,
) -> (String, Value, Value, Uuid) {
    let (path, saved) = fixture(state, pool, actor).await;
    let example = variant(
        "en-GB",
        "We sat on the river bank.",
        vec![translation("我们坐在银行里。")],
        vec![recording(state, pool, actor, "en-GB").await],
    );
    let sentence = add_example(state, actor, &example).await;
    let mut draft = saved["draft"].clone();
    draft["senses"][0]["sentence_ids"] = json!([sentence]);
    let (status, updated) = full_call(
        state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    (path, draft, example, sentence)
}

#[sqlx::test]
async fn semantic_review_rejects_wrong_profile_then_allows_explicit_retry(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, true, None).await;
    enable_semantic_review(&mut state);
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let (status, error) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{error}");
    let (_, pending) = negotiated(&state, actor, &path, true).await;
    assert_eq!(pending["issues"][0]["field"], "sentence_review_pending");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (status, errors) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{errors}");
    assert_eq!(errors["issues"].as_array().unwrap().len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let recorded: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT model FROM lexicon_next.example_review_items")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(recorded, ["deepseek-flash"]);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_blocks_both_clients_and_requires_each_current_confirmation(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    let (path, draft, mut example, sentence) = review_fixture(&state, &pool, actor).await;
    let (_, without) = request(&state, actor, "GET", "/capabilities", &Value::Null, &[]).await;
    assert!(without.get("sentence_review_items").is_none());
    let (_, with) = request(
        &state,
        actor,
        "GET",
        "/capabilities",
        &Value::Null,
        &[("x-tsz-next-sentence-review-items", "v1")],
    )
    .await;
    assert_eq!(with["sentence_review_items"], true);
    let (status, pending) = negotiated(&state, actor, &path, true).await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending["can_publish"], false);
    assert_eq!(pending["issues"][0]["field"], "sentence_review_pending");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let (status, review) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["can_publish"], false);
    let issues = review["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2, "{review}");
    let usage = issues
        .iter()
        .find(|v| v["field"] == "sentence_usage_review")
        .unwrap();
    let translation = issues
        .iter()
        .find(|v| v["field"] == "sentence_translation_review")
        .unwrap();
    assert_eq!(usage["sense_id"], draft["senses"][0]["id"]);
    assert_eq!(
        translation["translation_id"],
        example["translations"][0]["id"]
    );
    assert_ne!(usage["review_item_id"], translation["review_item_id"]);
    let legacy = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(legacy["can_publish"], false);
    assert!(
        legacy["issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.as_object().unwrap().len() == 3)
    );
    let (status, _) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&review),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let confirm_path = |issue: &Value| {
        format!(
            "{path}/review-items/{}/confirm",
            issue["review_item_id"].as_str().unwrap()
        )
    };
    let confirm = |issue: &Value| json!({"request_id":Uuid::now_v7(),"base_revision":3,"content_version":issue["content_version"]});
    let other_editor = publisher(&pool).await;
    assert_eq!(
        full_call(
            &state,
            other_editor,
            "POST",
            &confirm_path(usage),
            confirm(usage)
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let cmd = confirm(usage);
    let (status, accepted) =
        full_call(&state, actor, "POST", &confirm_path(usage), cmd.clone()).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["confirmed"], true);
    assert_eq!(
        full_call(&state, actor, "POST", &confirm_path(usage), cmd.clone())
            .await
            .1,
        accepted
    );
    let mut reused = confirm(translation);
    reused["request_id"] = cmd["request_id"].clone();
    assert_eq!(
        full_call(&state, actor, "POST", &confirm_path(translation), reused)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (_, partially) = negotiated(&state, actor, &path, false).await;
    assert_eq!(
        partially["issues"].as_array().unwrap(),
        std::slice::from_ref(translation)
    );

    example["translations"][0]["content"]["text"] = json!("我们坐在河岸上。");
    edit_example(&state, actor, sentence, 1, &example).await;
    let (_, after_edit) = negotiated(&state, actor, &path, false).await;
    let remaining = &after_edit["issues"][0];
    assert_eq!(
        after_edit["issues"].as_array().unwrap().len(),
        1,
        "{after_edit}"
    );
    assert_eq!(remaining["review_item_id"], translation["review_item_id"]);
    assert_ne!(remaining["content_version"], translation["content_version"]);
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &confirm_path(translation),
            confirm(translation)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &confirm_path(remaining),
            confirm(remaining)
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, ready) = negotiated(&state, actor, &path, false).await;
    assert_eq!(ready["can_publish"], true, "{ready}");
    assert_ne!(ready["preview_token"], review["preview_token"]);
    let (status, result) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&ready),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_deduplicates_inflight_checks_and_discards_stale_results(pool: PgPool) {
    let actor = publisher(&pool).await;
    let gate = Arc::new(Gate::default());
    let (mut state, calls, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, _, mut example, sentence) = review_fixture(&state, &pool, actor).await;
    let first = tokio::spawn({
        let state = state.clone();
        let path = path.clone();
        async move { negotiated(&state, actor, &path, false).await }
    });
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    let (status, pending) = tokio::time::timeout(
        Duration::from_secs(3),
        negotiated(&state, actor, &path, false),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending["issues"][0]["field"], "sentence_review_pending");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    example["translations"][0]["content"]["text"] = json!("我们坐在河岸上。");
    edit_example(&state, actor, sentence, 1, &example).await;
    gate.resume.notify_one();
    let (status, first_result) = first.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{first_result}");
    assert!(
        first_result["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["field"] == "sentence_review_pending")
    );
    let saved: Vec<String> =
        sqlx::query_scalar("SELECT verdict FROM lexicon_next.example_review_items")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(saved, ["mismatch"], "only the unchanged usage is saved");
    let (status, reviewed) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["issues"].as_array().unwrap().len(), 1);
    assert_eq!(reviewed["issues"][0]["field"], "sentence_usage_review");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_saves_unchanged_item_before_stale_preview_conflict(pool: PgPool) {
    let actor = publisher(&pool).await;
    let gate = Arc::new(Gate::default());
    let (mut state, _, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, mut draft, _, _) = review_fixture(&state, &pool, actor).await;
    let first = tokio::spawn({
        let state = state.clone();
        let path = path.clone();
        async move { negotiated(&state, actor, &path, false).await }
    });
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    draft["senses"][0]["definitions"][0]["text"] = json!("a different meaning");
    let (status, body) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    gate.resume.notify_one();
    assert_eq!(first.await.unwrap().0, StatusCode::CONFLICT);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon_next.example_review_items")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "the unchanged translation is still committed");
    server.abort();
}

#[sqlx::test]
async fn recovery_replay_and_read_only_status_keep_state_without_legacy_fields(pool: PgPool) {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    let actor = publisher(&pool).await;
    let mut state = strict(with_storage(&pool).0);
    enable_semantic_review(&mut state);
    let rows = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let recovered = Arc::new(AtomicUsize::new(0));
    let recorded = rows.clone();
    let counter = recovered.clone();
    let router = axum::Router::new()
        .route("/v2/lexicon/entry-assistant/direct/review-status-v2", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let recorded = recorded.clone();
            async move {
                let rows = recorded.lock().unwrap();
                let results: Vec<_> = body["keys"].as_array().unwrap().iter().filter_map(|key| rows.get(key.as_str().unwrap()).cloned()).collect();
                ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], axum::Json(json!({"items":results})))
            }
        }))
        .route("/v2/lexicon/entry-assistant/direct/review-examples-v2", axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
            let rows = rows.clone(); let count = counter.clone();
            async move {
                let mut rows = rows.lock().unwrap();
                let results: Vec<_> = body["items"].as_array().unwrap().iter().map(|item| {
                    let key = item["review_key"].as_str().unwrap();
                    let row = rows.entry(key.to_owned()).or_insert_with(|| json!({"review_key":key,"state":"not_sent","attempt_id":Uuid::now_v7(),"reason":"example_review_not_sent","recoverable":true}));
                    if body["recover"].as_array().unwrap().iter().any(|request| request["review_key"] == key) && row["state"] != "succeeded" {
                        count.fetch_add(1, Ordering::SeqCst);
                        *row = json!({"review_key":key,"state":"succeeded","attempt_id":Uuid::now_v7(),"verdict":"consistent","reported_model":"deepseek-flash"});
                    }
                    row.clone()
                }).collect();
                ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], axum::Json(json!({"profile":"deepseek-api-v1","batch_key":headers["x-tsz-review-batch"].to_str().unwrap(),"items":results})))
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{address}"),
        outbound_token: "unit-test".into(),
        client: reqwest::Client::new(),
    }));
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let (status, first) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let target = first["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["field"] == "sentence_review_recoverable")
        .unwrap();
    let reference = target["message"]
        .as_str()
        .unwrap()
        .split_once('（')
        .unwrap()
        .1
        .trim_end_matches('）');
    let url = format!("{path}/publication-preview");
    let original = json!({"base_revision":3,"base_lifecycle_revision":1});
    let (_, refresh) = request(
        &state,
        actor,
        "POST",
        &url,
        &json!({"base_revision":3,"base_lifecycle_revision":1,"poll_only":true}),
        &[],
    )
    .await;
    let pending = refresh["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["field"] == "sentence_review_recoverable")
        .unwrap();
    assert!(pending["message"].as_str().unwrap().contains(reference));
    assert_eq!(pending.as_object().unwrap().len(), 3);
    let entry = Uuid::parse_str(path.rsplit('/').next().unwrap()).unwrap();
    sqlx::query("INSERT INTO lexicon_next.example_review_leases(entry_id,claim_id,expires_at) VALUES($1,$2,now()+interval '10 seconds')")
        .bind(entry).bind(Uuid::now_v7()).execute(&pool).await.unwrap();
    let header = [("x-tsz-example-review-recover", reference)];
    assert_eq!(
        request(&state, actor, "POST", &url, &original, &header)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(recovered.load(Ordering::SeqCst), 0);
    sqlx::query("DELETE FROM lexicon_next.example_review_leases WHERE entry_id=$1")
        .bind(entry)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        request(&state, actor, "POST", &url, &original, &header)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&state, actor, "POST", &url, &original, &header)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(recovered.load(Ordering::SeqCst), 1);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_preserves_unchanged_legacy_confirmation(pool: PgPool) {
    use sha2::{Digest, Sha256};
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    let (path, draft, example, _) = review_fixture(&state, &pool, actor).await;
    let (status, preview) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let translation = preview["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["field"] == "sentence_translation_review")
        .unwrap();
    let id = Uuid::parse_str(translation["review_item_id"].as_str().unwrap()).unwrap();
    let body = json!({"kind":"translation","headword":draft["headword"],"target_locale":"en-GB",
        "medium_locale":"zh-Hans","example":example["content"]["text"],
        "translation":example["translations"][0]["content"]["text"]});
    let previous = json!([
        "example-review-v1",
        "opencode/opencode/deepseek-v4.1-flash-free",
        body,
        null
    ]);
    let version: String = Sha256::digest(previous.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    sqlx::query("UPDATE lexicon_next.example_review_items SET checked_version=$2,confirmed_version=$2 WHERE id=$1")
        .bind(id).bind(&version).execute(&pool).await.unwrap();
    let (status, replay) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let issues = replay["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{replay}");
    assert_eq!(issues[0]["field"], "sentence_usage_review");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_does_not_commit_after_its_session_is_revoked(pool: PgPool) {
    use tsz_rust::admin::ADMIN_REFRESH_TOKEN_COOKIE;

    let actor = publisher(&pool).await;
    let session = Uuid::now_v7();
    let refresh = Uuid::now_v7().to_string();
    sqlx::query("INSERT INTO admin_refresh_tokens(id,admin_id,session_id,token_hash,expires_at,last_activity_at) VALUES($1,$2,$1,$3,now()+interval '1 hour',now())")
        .bind(session).bind(actor).bind(tsz_rust::platform::hash_token(&refresh))
        .execute(&pool).await.unwrap();
    let gate = Arc::new(Gate::default());
    let (mut state, calls, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let app = tsz_rust::router(state.clone());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/admin/auth/refresh")
                .header("cookie", format!("{ADMIN_REFRESH_TOKEN_COOKIE}={refresh}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let request = Request::builder()
        .method("POST")
        .uri(format!("{ROOT}{path}/publication-preview"))
        .header(
            "authorization",
            format!("Bearer {}", response["access_token"].as_str().unwrap()),
        )
        .header("content-type", "application/json")
        .header("x-tsz-next-sentence-review-items", "v1")
        .body(Body::from(
            json!({"base_revision":3,"base_lifecycle_revision":1}).to_string(),
        ))
        .unwrap();
    let pending = tokio::spawn(app.oneshot(request));
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    sqlx::query("UPDATE admin_refresh_tokens SET revoked_at=now() WHERE session_id=$1")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    gate.resume.notify_one();
    assert_eq!(
        pending.await.unwrap().unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let (status, result) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_requires_confirmation_of_replacement_translation(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, _, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    let (path, _, mut example, sentence) = review_fixture(&state, &pool, actor).await;
    let (_, first) = negotiated(&state, actor, &path, false).await;
    let first_id = example["translations"][0]["id"].clone();
    assert!(
        first["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["translation_id"] == first_id)
    );
    example["translations"] = json!([translation("我们坐在河岸上。")]);
    edit_example(&state, actor, sentence, 1, &example).await;
    let (status, replacement) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{replacement}");
    let item = replacement["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["field"] == "sentence_translation_review")
        .unwrap();
    assert_eq!(item["translation_id"], example["translations"][0]["id"]);
    let result = full_call(&state,actor,"POST",&format!("{path}/review-items/{}/confirm",item["review_item_id"].as_str().unwrap()),
        json!({"request_id":Uuid::now_v7(),"base_revision":3,"content_version":item["content_version"]})).await;
    assert_eq!(result.0, StatusCode::OK, "{}", result.1);
    let (_, remaining) = negotiated(&state, actor, &path, false).await;
    assert_eq!(remaining["issues"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["issues"][0]["field"], "sentence_usage_review");
    server.abort();
}

#[sqlx::test]
async fn semantic_review_keeps_confirmation_when_an_existing_translation_replaces_it(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, _, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    let (path, _, mut example, sentence) = review_fixture(&state, &pool, actor).await;
    let mut accepted = translation("我们坐在河岸上。");
    assert!(example["translations"][0]["id"].is_string());
    example["translations"]
        .as_array_mut()
        .unwrap()
        .push(accepted.clone());
    edit_example(&state, actor, sentence, 1, &example).await;
    let (status, before) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert!(
        before["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["translation_id"] == example["translations"][0]["id"])
    );
    assert!(
        before["issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["translation_id"] != accepted["id"])
    );
    accepted["content"]["text"] = json!("我们在河岸边坐着。");
    example["translations"] = json!([accepted]);
    edit_example(&state, actor, sentence, 2, &example).await;
    let (status, revised) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    assert!(
        revised["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["field"] == "sentence_translation_review"
                && row["translation_id"] == example["translations"][0]["id"])
    );
    server.abort();
}

#[sqlx::test]
async fn semantic_review_confirms_both_revised_and_replaced_disputed_translations(pool: PgPool) {
    use sha2::{Digest, Sha256};

    let actor = publisher(&pool).await;
    let (mut state, _, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    let (path, draft, mut example, sentence) = review_fixture(&state, &pool, actor).await;
    let mut ids = [Uuid::now_v7(), Uuid::now_v7()];
    ids.sort_unstable_by_key(|id| {
        Sha256::digest(
            serde_json::to_vec(&json!([
                draft["senses"][0]["id"],
                sentence,
                example["id"],
                id
            ]))
            .unwrap(),
        )
    });
    let mut retained = translation("我们坐在店里。");
    retained["id"] = json!(ids[0]);
    example["translations"]
        .as_array_mut()
        .unwrap()
        .push(retained.clone());
    edit_example(&state, actor, sentence, 1, &example).await;
    let (status, first) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        first["issues"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["field"] == "sentence_translation_review")
            .count(),
        2
    );
    retained["content"]["text"] = json!("我们坐在河岸上。");
    let mut replacement = translation("我们在河岸边坐着。");
    replacement["id"] = json!(ids[1]);
    example["translations"] = json!([retained, replacement]);
    edit_example(&state, actor, sentence, 2, &example).await;
    let (status, revised) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    for id in ids {
        assert!(
            revised["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["field"] == "sentence_translation_review"
                    && row["translation_id"] == json!(id)),
            "{revised}"
        );
    }
    server.abort();
}

#[sqlx::test]
async fn semantic_review_invalidates_confirmation_when_later_meaning_text_changes(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    let (path, mut draft, _, _) = review_fixture(&state, &pool, actor).await;
    let mut added = draft["senses"][0]["definitions"][0].clone();
    for i in 0..7 {
        added["id"] = json!(Uuid::now_v7());
        added["text"] = json!(format!("Sense reference {i}"));
        draft["senses"][0]["definitions"]
            .as_array_mut()
            .unwrap()
            .push(added.clone());
    }
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":3,"draft":draft})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, first) = request(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        &json!({"base_revision":4,"base_lifecycle_revision":1}),
        &[("x-tsz-next-sentence-review-items", "v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let usage = first["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["field"] == "sentence_usage_review")
        .unwrap();
    let cmd = json!({"request_id":Uuid::now_v7(),"base_revision":4,"content_version":usage["content_version"]});
    let confirm = format!(
        "{path}/review-items/{}/confirm",
        usage["review_item_id"].as_str().unwrap()
    );
    assert_eq!(
        full_call(&state, actor, "POST", &confirm, cmd).await.0,
        StatusCode::OK
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let last = draft["senses"][0]["definitions"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap();
    last["text"] = json!("A meaning changed outside the prompt's eight examples.");
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":4,"draft":draft})
        )
        .await
        .0,
        StatusCode::OK
    );
    let next = checked(&state, actor, &path, 5, 1).await;
    assert!(
        next["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["field"] == "sentence_usage_review")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_migration_round_trip_preserves_lexicon_drafts(pool: PgPool) {
    let actor = publisher(&pool).await;
    let state = strict(with_storage(&pool).0);
    let (path, saved) = fixture(&state, &pool, actor).await;
    sqlx::raw_sql(include_str!(
        "../../migrations/20261209120000_next_example_reviews.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        full_call(&state, actor, "GET", &path, Value::Null).await.1["draft"],
        saved["draft"]
    );
    sqlx::raw_sql(include_str!(
        "../../migrations/20261209120000_next_example_reviews.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        full_call(&state, actor, "GET", &path, Value::Null).await.1["draft"],
        saved["draft"]
    );
}

fn enable_semantic_review(state: &mut AppState) {
    state.lexicon_next_example_review_required = true;
}
