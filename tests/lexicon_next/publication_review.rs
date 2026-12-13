use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

#[derive(Default)]
struct Gate {
    call: usize,
    entered: Notify,
    resume: Notify,
    lost_response: Option<Arc<std::sync::Mutex<Vec<Value>>>>,
}

async fn semantic_state(
    pool: &PgPool,
    wrong_profile_on_first_call: bool,
    gate: Option<Arc<Gate>>,
) -> (AppState, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let mut state = strict(with_storage(pool).0);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let receipts = gate.as_ref().and_then(|gate| gate.lost_response.clone());
    let upstream = axum::Router::new().route(
        "/v2/lexicon/entry-assistant/direct/review-examples-v2",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let count = count.clone();
                let gate = gate.clone();
                async move {
                    let call = count.fetch_add(1, Ordering::SeqCst);
                    if let Some(gate) = gate
                        && call == gate.call
                    {
                        if let Some(results) = &gate.lost_response {
                            *results.lock().unwrap() = vec![
                                json!({"review_key":body["items"][0]["review_key"],"state":"succeeded","attempt_id":Uuid::now_v7(),"verdict":"consistent","reported_model":"deepseek-flash"}),
                                json!({"review_key":body["items"][1]["review_key"],"state":"unknown","attempt_id":Uuid::now_v7()}),
                            ];
                        }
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
    ).route("/v2/lexicon/entry-assistant/direct/review-status-v2", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
        let mut items = receipts.as_ref().map(|rows| rows.lock().unwrap().clone()).unwrap_or_default();
        items.retain(|row| body["keys"].as_array().unwrap().contains(&row["review_key"]));
        async move { ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], axum::Json(json!({"items":items}))) }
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
async fn publication_preview_waits_for_slow_review_and_reuses_the_verdict(pool: PgPool) {
    let actor = publisher(&pool).await;
    let gate = Arc::new(Gate::default());
    let (mut state, calls, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let delay = async {
        tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
            .await
            .unwrap();
        // Advance only the external wait. Keep the database and socket I/O on real time.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(25)).await;
        tokio::time::resume();
        tokio::time::sleep(Duration::from_millis(2)).await;
        gate.resume.notify_one();
    };
    let ((status, preview), ()) = tokio::join!(negotiated(&state, actor, &path, false), delay);
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["issues"].as_array().unwrap().len(), 2);
    let (status, again) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again, preview);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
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
    assert_eq!(status, StatusCode::CONFLICT, "{first_result}");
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

async fn publication_check_task(
    state: &AppState,
    pool: &PgPool,
    actor: Uuid,
    path: &str,
    status: &str,
    issues: &Value,
) -> Value {
    let (code, task) = full_call(state, actor, "POST", &format!("{path}/assistant-tasks"),
        json!({"request_id":Uuid::now_v7(),"base_revision":3,"target_locale":"en-GB","medium_locale":"zh-Hans"})).await;
    assert_eq!(code, StatusCode::OK, "{task}");
    let id: Uuid = serde_json::from_value(task["task_id"].clone()).unwrap();
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status=$2,stage='publication_check',issues=$3 WHERE id=$1")
        .bind(id).bind(status).bind(issues).execute(pool).await.unwrap();
    task["task_id"].clone()
}

#[sqlx::test]
async fn assistant_editor_can_read_and_submit_only_current_confirmation_refs(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    state.lexicon_next_entry_assistant_enabled = true;
    let (path, _, mut example, sentence) = review_fixture(&state, &pool, actor).await;
    let (status, preview) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let task = publication_check_task(
        &state,
        &pool,
        actor,
        &path,
        "needs_review",
        &preview["issues"],
    )
    .await;
    sqlx::query(
        "DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.publish'",
    )
    .bind(actor)
    .execute(&pool)
    .await
    .unwrap();
    example["translations"][0]["content"]["text"] = json!("我们坐在河岸上。");
    edit_example(&state, actor, sentence, 1, &example).await;
    let (status, latest) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/assistant-tasks/latest"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(latest["task"]["task_id"], task);
    assert_eq!(latest["task"]["status"], "needs_review", "{latest}");
    let issues = latest["task"]["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    let usage = &issues[0];
    assert_eq!(usage["field"], "sentence_usage_review");
    let confirm_path = format!(
        "{path}/review-items/{}/confirm",
        usage["review_item_id"].as_str().unwrap()
    );
    let (status, response) = full_call(&state, actor, "POST", &confirm_path,
        json!({"request_id":Uuid::now_v7(),"base_revision":3,"content_version":usage["content_version"]})).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        negotiated(&state, actor, &path, false).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publications"),
            command(&preview)
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[sqlx::test]
async fn assistant_editor_can_read_confirmation_refs_after_recovery(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    state.lexicon_next_entry_assistant_enabled = true;
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let (status, preview) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    // A recovery wrote the confirmation evidence, but the task row still has its earlier diagnostic.
    let pending = json!([{"node_id":Uuid::now_v7(), "field":"sentence_review_recoverable", "message":"retry reference"}]);
    let task =
        publication_check_task(&state, &pool, actor, &path, "needs_attention", &pending).await;
    sqlx::query(
        "DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.publish'",
    )
    .bind(actor)
    .execute(&pool)
    .await
    .unwrap();
    let (status, latest) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/assistant-tasks/latest"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(latest["task"]["task_id"], task);
    assert_eq!(latest["task"]["status"], "needs_review", "{latest}");
    let issues = latest["task"]["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2, "{latest}");
    assert!(
        issues.iter().all(
            |issue| issue["review_item_id"].is_string() && issue["content_version"].is_string()
        )
    );
    let usage = &issues[0];
    let path_to_confirm = format!(
        "{path}/review-items/{}/confirm",
        usage["review_item_id"].as_str().unwrap()
    );
    assert_eq!(full_call(&state, actor, "POST", &path_to_confirm,
        json!({"request_id":Uuid::now_v7(),"base_revision":3,"content_version":usage["content_version"]})).await.0, StatusCode::OK);
    assert_eq!(
        negotiated(&state, actor, &path, false).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[sqlx::test]
async fn assistant_latest_keeps_one_task_snapshot_during_concurrent_retry(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    state.lexicon_next_entry_assistant_enabled = true;
    let (path, draft, _, _) = review_fixture(&state, &pool, actor).await;
    let (status, preview) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let task_id: Uuid = serde_json::from_value(
        publication_check_task(
            &state,
            &pool,
            actor,
            &path,
            "needs_review",
            &preview["issues"],
        )
        .await,
    )
    .unwrap();
    let (status, changed) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["revision"], 4);
    // A gate on the view column pauses the SELECT after it has chosen its MVCC snapshot.
    // The old implementation then runs a second SELECT for the refreshed task's basis.
    sqlx::raw_sql("ALTER TABLE lexicon_next.entry_assistant_tasks RENAME TO fixture_tasks;
        CREATE FUNCTION lexicon_next.fixture_task_status(observed text) RETURNS text LANGUAGE plpgsql AS $$
        BEGIN PERFORM pg_advisory_xact_lock(445510); RETURN observed; END; $$;
        CREATE VIEW lexicon_next.entry_assistant_tasks AS SELECT id,entry_id,base_revision,target_locale,
            medium_locale,lexicon_next.fixture_task_status(status) AS status,stage,audio_ready,audio_total,issues,
            basis,preview_token,model,created_at FROM lexicon_next.fixture_tasks;")
        .execute(&pool).await.unwrap();
    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(445510)")
        .execute(&mut *held)
        .await
        .unwrap();
    let latest = tokio::spawn({
        let state = state.clone();
        let url = format!("{path}/assistant-tasks/latest");
        async move { full_call(&state, actor, "GET", &url, Value::Null).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype='advisory' AND objid=445510 AND NOT granted)")
                .fetch_one(&pool).await.unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    sqlx::query("UPDATE lexicon_next.fixture_tasks SET base_revision=4,basis=jsonb_set(basis,'{entry,revision}','4') WHERE id=$1")
        .bind(task_id).execute(&pool).await.unwrap();
    held.commit().await.unwrap();
    let (status, observed) = latest.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{observed}");
    assert_eq!(observed["task"]["base_revision"], 3);
    assert_eq!(observed["task"]["status"], "needs_attention", "{observed}");
    assert_eq!(
        observed["task"]["issues"][0]["field"],
        "assistant_readiness_stale"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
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
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = requests.clone();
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
            let rows = rows.clone(); let count = counter.clone(); let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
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
    state.lexicon_next_entry_assistant_enabled = true;
    let task_id = publication_check_task(
        &state,
        &pool,
        actor,
        &path,
        "needs_attention",
        &first["issues"],
    )
    .await;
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
    let writes = requests.load(Ordering::SeqCst);
    let (status, latest) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/assistant-tasks/latest"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(latest["task"]["task_id"], task_id);
    let issues = latest["task"]["issues"].as_array().unwrap();
    assert!(
        issues
            .iter()
            .all(|issue| !issue["message"].as_str().unwrap().contains(reference)),
        "{latest}"
    );
    let remaining = issues
        .iter()
        .find(|issue| issue["field"] == "sentence_review_recoverable")
        .unwrap();
    let remaining = remaining["message"]
        .as_str()
        .unwrap()
        .split_once('（')
        .unwrap()
        .1
        .trim_end_matches('）');
    assert_eq!(recovered.load(Ordering::SeqCst), 1);
    assert_eq!(requests.load(Ordering::SeqCst), writes);
    assert_eq!(
        request(
            &state,
            actor,
            "POST",
            &url,
            &original,
            &[("x-tsz-example-review-recover", remaining)]
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, latest) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/assistant-tasks/latest"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(latest["task"]["status"], "ready", "{latest}");
    assert_eq!(latest["task"]["issues"], json!([]));
    assert_eq!(recovered.load(Ordering::SeqCst), 2);
    assert_eq!(requests.load(Ordering::SeqCst), writes + 1);
    let task_id: Uuid = serde_json::from_value(task_id).unwrap();
    let (model, persisted_status): (String, String) =
        sqlx::query_as("SELECT model,status FROM lexicon_next.entry_assistant_tasks WHERE id=$1")
            .bind(task_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(model, "deepseek-api-v1");
    assert_eq!(
        persisted_status, "needs_attention",
        "latest is only a projection"
    );
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET model='legacy' WHERE id=$1")
        .bind(task_id)
        .execute(&pool)
        .await
        .unwrap();
    let (_, legacy) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/assistant-tasks/latest"),
        Value::Null,
    )
    .await;
    assert_eq!(legacy["task"]["status"], "needs_attention");
    assert_eq!(
        legacy["task"]["issues"][0]["field"],
        "assistant_configuration_conflict"
    );
    assert_eq!(requests.load(Ordering::SeqCst), writes + 1);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_saves_unchanged_translation_with_new_inherited_obligation(pool: PgPool) {
    let actor = publisher(&pool).await;
    let gate = Arc::new(Gate {
        call: 1,
        ..Gate::default()
    });
    let (mut state, calls, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, _, mut example, sentence) = review_fixture(&state, &pool, actor).await;
    let (status, first) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let disputed = first["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["field"] == "sentence_translation_review")
        .unwrap();
    let disputed_id = disputed["review_item_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let replacement = translation("我们坐在河岸上。");
    example["translations"]
        .as_array_mut()
        .unwrap()
        .push(replacement.clone());
    edit_example(&state, actor, sentence, 1, &example).await;
    let pending = tokio::spawn({
        let state = state.clone();
        let path = path.clone();
        async move { negotiated(&state, actor, &path, false).await }
    });
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    example["translations"] = json!([replacement]);
    edit_example(&state, actor, sentence, 2, &example).await;
    gate.resume.notify_one();
    let response = pending.await.unwrap();
    let (status, current) = negotiated(&state, actor, &path, true).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert!(
        current["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["field"] == "sentence_translation_review"
                && row["translation_id"] == replacement["id"]
                && row["review_item_id"].is_string()
                && row["content_version"].is_string()),
        "{current}"
    );
    assert_eq!(response.0, StatusCode::CONFLICT, "{}", response.1);
    let superseded: bool =
        sqlx::query_scalar("SELECT superseded FROM lexicon_next.example_review_items WHERE id=$1")
            .bind(disputed_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(superseded);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[sqlx::test]
async fn semantic_review_cannot_write_back_to_a_sealed_test_run(pool: PgPool) {
    use tsz_rust::{platform::storage::ObjectStorageConfig, test_resources::TestResourcesConfig};
    let actor = publisher(&pool).await;
    let gate = Arc::new(Gate::default());
    let (mut state, _, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let entry = path.rsplit('/').next().unwrap().parse::<Uuid>().unwrap();
    let run = "review-seal-regression";
    let storage = ObjectStorageConfig::from_pairs(
        [
            ("OBJECT_STORAGE_SPACES", "audio"),
            ("OBJECT_STORAGE_AUDIO_BACKEND", "oss"),
            (
                "OBJECT_STORAGE_AUDIO_OSS_ENDPOINT",
                "https://storage.invalid",
            ),
            ("OBJECT_STORAGE_AUDIO_OSS_REGION", "local"),
            ("OBJECT_STORAGE_AUDIO_OSS_BUCKET", "test-bucket"),
            ("OBJECT_STORAGE_AUDIO_OSS_ROOT", "/audio"),
            ("OBJECT_STORAGE_AUDIO_OSS_ACCESS_KEY_ID", "test-id"),
            ("OBJECT_STORAGE_AUDIO_OSS_ACCESS_KEY_SECRET", "test-secret"),
            ("OBJECT_STORAGE_AUDIO_PRIVACY", "private"),
            ("OBJECT_STORAGE_AUDIO_MAX_OBJECT_SIZE_BYTES", "1024"),
            ("OBJECT_STORAGE_AUDIO_PRESIGN_TTL_SECONDS", "60"),
            ("OBJECT_STORAGE_AUDIO_CACHE_CONTROL", "none"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned())),
    )
    .unwrap();
    state.test_resources = TestResourcesConfig::from_pairs(
        &[
            (
                "TEST_RESOURCES_OSS_ENDPOINT".into(),
                "https://storage.invalid".into(),
            ),
            ("TEST_RESOURCES_OSS_REGION".into(), "local".into()),
            ("TEST_RESOURCES_OSS_ACCESS_KEY_ID".into(), "test-id".into()),
            (
                "TEST_RESOURCES_OSS_ACCESS_KEY_SECRET".into(),
                "test-secret".into(),
            ),
            ("TEST_RESOURCES_ADMIN_IDS".into(), actor.to_string()),
        ],
        &storage,
    )
    .unwrap()
    .map(Arc::new);
    sqlx::query("INSERT INTO lexicon_next.test_resource_runs(run_id,actor_id) VALUES($1,$2)")
        .bind(run)
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO lexicon_next.test_resource_entries(run_id,entry_id,actor_id) VALUES($1,$2,$3)",
    )
    .bind(run)
    .bind(entry)
    .bind(actor)
    .execute(&pool)
    .await
    .unwrap();
    let pending = tokio::spawn(async move {
        request(
            &state,
            actor,
            "POST",
            &format!("{path}/publication-preview"),
            &json!({"base_revision":3,"base_lifecycle_revision":1}),
            &[("X-TSZ-Test-Run", run)],
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    sqlx::query("UPDATE lexicon_next.test_resource_runs SET purge_request_id=$2,purge_request='{}' WHERE run_id=$1")
        .bind(run).bind(Uuid::now_v7()).execute(&pool).await.unwrap();
    gate.resume.notify_one();
    let (status, response) = pending.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    let state: (i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM lexicon_next.example_review_items), (SELECT count(*) FROM lexicon_next.example_review_leases)")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(state, (0, 0));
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

#[sqlx::test]
async fn preview_with_little_time_left_does_not_dispatch_a_paid_review(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (mut state, calls, server) = semantic_state(&pool, false, None).await;
    enable_semantic_review(&mut state);
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE lexicon_next.entries IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let delayed_prepare = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM pg_locks
                     WHERE relation='lexicon_next.entries'::regclass AND NOT granted
                       AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))",
                ).fetch_one(&mut *lock).await.unwrap();
                if waiting { break; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        // At this point a complete paid attempt can no longer fit the work budget.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(24)).await;
        tokio::time::resume();
        lock.rollback().await.unwrap();
    };
    let ((status, error), ()) =
        tokio::join!(negotiated(&state, actor, &path, false), delayed_prepare);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{error}");
    assert_eq!(error["detail"], "例句语义检查未完成，请重新检查");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let leases: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon_next.example_review_leases")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(leases, 0);
    let (status, preview) = negotiated(&state, actor, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[sqlx::test]
async fn disconnected_preview_recovers_receipts_without_resending_unknown_items(pool: PgPool) {
    let actor = publisher(&pool).await;
    let gate = Arc::new(Gate {
        lost_response: Some(Default::default()),
        ..Gate::default()
    });
    let (mut state, calls, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let first = tokio::spawn({
        let state = state.clone();
        let path = path.clone();
        async move { negotiated(&state, actor, &path, false).await }
    });
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    gate.resume.notify_one();
    // Simulate expiry of the committed lease after the handler was dropped.
    let id = Uuid::parse_str(path.rsplit('/').next().unwrap()).unwrap();
    let result = sqlx::query(
        "UPDATE lexicon_next.example_review_leases SET expires_at=now() WHERE entry_id=$1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(result.rows_affected(), 1);
    for poll_only in [true, false, false] {
        let (status, preview) = negotiated(&state, actor, &path, poll_only).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["can_publish"], false);
        assert!(
            preview["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["field"] == "sentence_review_unknown"),
            "{preview}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let verdicts: Vec<String> = sqlx::query_scalar(
            "SELECT verdict FROM lexicon_next.example_review_items WHERE entry_id=$1",
        )
        .bind(id)
        .fetch_all(&pool)
        .await
        .unwrap();
        if poll_only {
            assert!(verdicts.is_empty());
        } else {
            assert_eq!(verdicts, ["consistent"]);
        }
    }
    server.abort();
}

#[sqlx::test]
async fn review_receipts_commit_before_the_final_catalog_check(pool: PgPool) {
    let actor = publisher(&pool).await;
    let gate = Arc::new(Gate::default());
    let (mut state, calls, server) = semantic_state(&pool, false, Some(gate.clone())).await;
    enable_semantic_review(&mut state);
    let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
    let preview = tokio::spawn(async move { negotiated(&state, actor, &path, false).await });
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    // A catalog writer may delay the final check, but must not delay storing
    // already paid verdicts or cause another attempt.
    let mut hold = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE catalog.sub_parts_of_speech IN EXCLUSIVE MODE")
        .execute(&mut *hold)
        .await
        .unwrap();
    gate.resume.notify_one();
    let stored = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let ready: bool = sqlx::query_scalar(
                "SELECT (SELECT count(*) FROM lexicon_next.example_review_items)=2
                 AND NOT EXISTS(SELECT FROM lexicon_next.example_review_leases)",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let waiting = !preview.is_finished();
    hold.rollback().await.unwrap();
    let (status, result) = preview.await.unwrap();
    server.abort();
    assert!(
        stored.is_ok(),
        "receipt write blocked by unrelated catalog lock"
    );
    assert!(waiting, "final check must still validate the catalog");
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["issues"].as_array().unwrap().len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[sqlx::test]
async fn late_reviews_cannot_commit_after_replacement_or_permission_loss(pool: PgPool) {
    for replace_lease in [true, false] {
        let actor = publisher(&pool).await;
        let gate = Arc::new(Gate::default());
        let (mut state, calls, server) = semantic_state(&pool, false, Some(gate.clone())).await;
        enable_semantic_review(&mut state);
        let (path, _, _, _) = review_fixture(&state, &pool, actor).await;
        let entry = Uuid::parse_str(path.rsplit('/').next().unwrap()).unwrap();
        let preview = tokio::spawn(async move { negotiated(&state, actor, &path, false).await });
        tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
            .await
            .unwrap();
        let replacement = Uuid::now_v7();
        let expected = if replace_lease {
            sqlx::query(
                "UPDATE lexicon_next.example_review_leases SET claim_id=$2 WHERE entry_id=$1",
            )
            .bind(entry)
            .bind(replacement)
            .execute(&pool)
            .await
            .unwrap();
            StatusCode::CONFLICT
        } else {
            sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.publish'")
                .bind(actor).execute(&pool).await.unwrap();
            StatusCode::FORBIDDEN
        };
        gate.resume.notify_one();
        let (status, body) = preview.await.unwrap();
        server.abort();
        assert_eq!(status, expected, "{body}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let lease: Option<Uuid> = sqlx::query_scalar(
            "SELECT claim_id FROM lexicon_next.example_review_leases WHERE entry_id=$1",
        )
        .bind(entry)
        .fetch_optional(&pool)
        .await
        .unwrap();
        assert_eq!(lease, replace_lease.then_some(replacement));
        let written: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM lexicon_next.example_review_items WHERE entry_id=$1)",
        )
        .bind(entry)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!written);
    }
}
