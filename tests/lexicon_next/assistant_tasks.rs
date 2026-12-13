use super::*;
use axum::response::IntoResponse;
use std::sync::{Arc, Mutex};
use tsz_rust::lexicon_next::assistant_tasks::run_once;

#[path = "assistant_audio.rs"]
mod audio;

const GRANTS: &[&str] = &[
    "words.access",
    "words.create",
    "words.edit",
    "sentences.access",
    "sentences.create",
    "sentences.edit",
];

async fn task_request(
    state: &AppState,
    actor: Uuid,
    entry: &Value,
    suffix: &str,
    method: &str,
    body: Value,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(format!(
            "{ROOT}/entries/{}{}",
            entry["id"].as_str().unwrap(),
            suffix
        ))
        .header(
            "authorization",
            format!(
                "Bearer {}",
                state.admin_token_manager.generate(actor, "admin").unwrap()
            ),
        )
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = tsz_rust::router(state.clone()).oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}

#[sqlx::test]
async fn assistant_commands_replay_without_creating_duplicate_active_tasks(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    enable(&mut state);
    let entry = create(&state, actor).await;
    let latest = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(latest, (StatusCode::OK, json!({"task":null})));
    let request_id = Uuid::now_v7();
    let input = json!({"request_id":request_id,"base_revision":1,"target_locale":"en-GB","medium_locale":"zh-Hans"});
    let (code, start) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks",
        "POST",
        input.clone(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{start}");
    assert_eq!(start["status"], "queued");
    assert_eq!(start["target_locale"], "en-GB");
    let (code, replay) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks",
        "POST",
        input.clone(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{replay}");
    assert_eq!(start["task_id"], replay["task_id"]);
    let mut second_click = input.clone();
    second_click["request_id"] = json!(Uuid::now_v7());
    let (status, duplicate) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks",
        "POST",
        second_click,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{duplicate}");
    assert_eq!(duplicate["task_id"], start["task_id"]);
    let mut other = input;
    other["target_locale"] = json!("en-US");
    assert_eq!(
        task_request(&state, actor, &entry, "/assistant-tasks", "POST", other)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let replay = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(replay.1["task"]["task_id"], start["task_id"]);
    let stranger = admin(&pool, GRANTS).await;
    assert_eq!(
        task_request(
            &state,
            stranger,
            &entry,
            "/assistant-tasks/latest",
            "GET",
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[derive(Clone, Copy, PartialEq)]
enum FakeOutcome {
    Draft,
    Failed,
    LostResponse,
    ScopeChanged,
    UntrustedConflict(usize),
    WrongProfile,
    WrongRun,
    UnknownGeneration,
    InputLimit,
    BudgetExhausted,
    OldAgent,
    FieldsOnly,
    Regional,
    NoChanges,
}

fn generation_problem(code: &str) -> Value {
    json!({"type":format!("urn:tsz-agent:problem:{code}"),"title":"Conflict","status":409,"detail":code,"code":code})
}

async fn fake_agent(
    state: &mut AppState,
    outcome: FakeOutcome,
) -> (Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    enable(state);
    let failure = outcome == FakeOutcome::Failed;
    let fields_only = outcome == FakeOutcome::FieldsOnly;
    let no_changes = outcome == FakeOutcome::NoChanges;
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let observed = calls.clone();
    let router=axum::Router::new().route("/v2/lexicon/entry-assistant/direct/advance",axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body):axum::Json<Value>| {
        let observed=observed.clone();
        async move {
            assert_eq!(headers["x-tsz-entry-assistant-profile"], "deepseek-api-v1");
            let scope=&body["scope"];
            assert_eq!(scope["target"],"en-GB");
            let mut seen=observed.lock().unwrap();
            let previous=seen.iter().filter(|v|v["scope"]["run_id"]==scope["run_id"]).count();
            seen.push(body.clone());
            if outcome == FakeOutcome::OldAgent {
                return StatusCode::NOT_FOUND.into_response();
            }
            if outcome == FakeOutcome::LostResponse && seen.len() == 1 {
                return StatusCode::BAD_GATEWAY.into_response();
            }
            if outcome == FakeOutcome::ScopeChanged && (seen.len() == 1 || previous > 0) {
                return (StatusCode::CONFLICT, [("x-tsz-entry-assistant-profile", "deepseek-api-v1"), ("content-type", "application/problem+json")], generation_problem("run_scope_changed").to_string()).into_response();
            }
            if let FakeOutcome::UntrustedConflict(case) = outcome && seen.len() == 1 {
                let (profile, problem) = match case {
                    0 => (None, generation_problem("run_scope_changed").to_string()),
                    1 => (Some("other"), generation_problem("run_scope_changed").to_string()),
                    2 => (Some("deepseek-api-v1"), generation_problem("review_conflict").to_string()),
                    3 => (Some("deepseek-api-v1"), "{\"code\":\"run_scope_changed\"}".into()),
                    _ => (Some("deepseek-api-v1"), format!("{}{}", generation_problem("run_scope_changed"), " ".repeat(300_001))),
                };
                let mut response = (StatusCode::CONFLICT, [("content-type", "application/problem+json")], problem).into_response();
                if let Some(profile) = profile {
                    response.headers_mut().insert("x-tsz-entry-assistant-profile", profile.parse().unwrap());
                }
                return response;
            }
            let example_error=match outcome {
                FakeOutcome::UnknownGeneration => "result_unknown",
                FakeOutcome::InputLimit => "entry_assistant_input_limit",
                FakeOutcome::BudgetExhausted => "entry_assistant_budget_exhausted",
                _ => "",
            };
            let done=failure || previous>0 || !example_error.is_empty();
            let steps:Vec<_>=scope["sections"].as_array().unwrap().iter().map(|section|json!({"section":section,
                "state":if (failure || !example_error.is_empty()) && section=="examples" {"failed"} else if done||section=="forms" {"completed"}else{"pending"},"error":if section=="examples" {example_error} else {""}})).collect();
            let next_sense=scope["senses"].as_array().unwrap().len();
            let next_example=scope["examples"].as_array().unwrap().len();
            let mut translations=vec![json!({"example":next_example,"text":"活动中心提供晚课。"})];
            if next_example>0 {translations.insert(0,json!({"example":0,"text":"把杯子放在中间。"}));}
            let mut proposals=json!({
              "forms":[{"pos":"noun","forms":[{"form_type":"base","is_regular":true,"uk":{"spelling":"centre","dict_phonetic":"sentə"},"us":{"spelling":"center","dict_phonetic":"sentər"}}]}],
              "senses":[{"pos":"noun","gloss":"公共活动中心","level":"A2"}],"groups":[{"sense":next_sense,"name_en":"Facilities","name_zh":"设施"}],
              "grammar":[{"pos":"noun","sub_pos":"N-COUNT","pattern":"a centre for + noun","other_pattern":"a center for + noun"}],
              "definitions":[{"sense":next_sense,"english":"a place for an activity","other_english":"a place for an activity","explanation":"开展活动的中心","grammar":0}],
              "equivalents":[{"sense":next_sense,"word":"活动中心"}],"relations":[],"dialect":[],
              "examples":[{"sense":next_sense,"text":"The centre offers evening classes.","level":"A2"}],
              "translations":translations
            });
            if outcome == FakeOutcome::Regional {
                proposals["definitions"] = json!([
                    {"sense":0,"english":"the middle of a place","other_english":"the middle part of a place","explanation":"中心位置","grammar":0},
                    {"sense":next_sense,"english":"a place for an activity","explanation":"开展活动的中心","grammar":1}
                ]);
                proposals["grammar"] = json!([
                    {"pos":"noun","sub_pos":"N-COUNT","pattern":"at the centre"},
                    {"pos":"noun","sub_pos":"V-I","pattern":"a centre for + noun","other_pattern":"a center for + noun"}
                ]);
            }
            if no_changes { for rows in proposals.as_object_mut().unwrap().values_mut() {*rows=json!([]);} }
            if fields_only { for name in ["examples","translations"] {proposals[name]=json!([]);} }
            let profile = if outcome == FakeOutcome::WrongProfile { "other" } else { "deepseek-api-v1" };
            let run = if outcome == FakeOutcome::WrongRun {json!(Uuid::nil())} else {scope["run_id"].clone()};
            ([("x-tsz-entry-assistant-profile", profile)], axum::Json(json!({"run_id":run,"base_revision":scope["base_revision"],"snapshot_id":scope["snapshot_id"],
              "done":done,"requires_human_review":true,"steps":steps,"proposals":proposals,"sources":[]}))).into_response()
        }
    })).route("/v2/lexicon/entry-assistant/direct/review-examples-v2",axum::routing::post(|headers: axum::http::HeaderMap, axum::Json(body):axum::Json<Value>| async move {
        let checks:Vec<_>=body["items"].as_array().unwrap().iter().map(|row|json!({"review_key":row["review_key"],"state":"succeeded","attempt_id":Uuid::now_v7(),"reported_model":"deepseek-flash","verdict":
            if row["content"]["kind"]=="usage" && row["content"]["example"].as_str().unwrap().contains("doubt") {"mismatch"} else {"consistent"}})).collect();
        ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], axum::Json(json!({"profile":"deepseek-api-v1","batch_key":headers["x-tsz-review-batch"].to_str().unwrap(),"items":checks})))
    })).route("/v2/lexicon/entry-assistant/direct/review-status-v2",axum::routing::post(|| async {
        ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], axum::Json(json!({"items":[]})))
    })).route("/v2/lexicon/entry-assistant/advance", axum::routing::post({
        let calls = calls.clone();
        move || async move {
            calls.lock().unwrap().push(json!("unexpected legacy fallback"));
            StatusCode::SERVICE_UNAVAILABLE
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{addr}"),
        outbound_token: "fixture-".repeat(5),
        client: reqwest::Client::new(),
    }));
    (
        calls,
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        }),
    )
}

async fn existing_example(state: &AppState, actor: Uuid) -> (Value, Uuid, Value) {
    use super::publications::full_call;
    let entry = create(state, actor).await;
    let id = Uuid::now_v7();
    let variant = json!({"id":Uuid::now_v7(),"locale":"en-GB","level":"A1","content":{"version":2,"text":"Put the cup in the centre.","annotations":[]},"translations":[]});
    let (status,body)=full_call(state,actor,"POST","/sentences",json!({"id":id,"target_language":"en","target_locale":"en-GB","medium_locale":"zh-Hans","variant":variant})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let mut value = draft();
    value["senses"][0]["sentence_ids"] = json!([id]);
    let (status, saved) = full_call(
        state,
        actor,
        "PUT",
        &format!("/entries/{}", entry["id"].as_str().unwrap()),
        json!({"expected_revision":1,"draft":value}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    (saved, id, variant)
}

pub(crate) async fn start_job(state: &AppState, actor: Uuid, entry: &Value) -> Uuid {
    let (status,json)=task_request(state,actor,entry,"/assistant-tasks","POST",json!({"request_id":Uuid::now_v7(),"base_revision":entry["revision"],"target_locale":"en-GB","medium_locale":"zh-Hans"})).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    serde_json::from_value(json["task_id"].clone()).unwrap()
}

pub(crate) async fn due(pool: &PgPool, id: Uuid) {
    sqlx::query(
        "UPDATE lexicon_next.entry_assistant_tasks SET next_run_at=clock_timestamp() WHERE id=$1",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test]
async fn assistant_rejects_wrong_profile_and_never_falls_back(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    for outcome in [
        FakeOutcome::WrongProfile,
        FakeOutcome::WrongRun,
        FakeOutcome::OldAgent,
    ] {
        let mut state = AppState::for_test(pool.clone());
        let (calls, server) = fake_agent(&mut state, outcome).await;
        let (draft, _, _) = existing_example(&state, actor).await;
        let id = start_job(&state, actor, &draft).await;
        assert!(run_once(&state).await.unwrap());
        assert_eq!(calls.lock().unwrap().len(), 1);
        let stored: (String, bool) = sqlx::query_as("SELECT status, save_plan IS NOT NULL FROM lexicon_next.entry_assistant_tasks WHERE id=$1")
            .bind(id).fetch_one(&pool).await.unwrap();
        assert_eq!(stored, ("failed".into(), false));
        let (status, reread) = super::publications::full_call(
            &state,
            actor,
            "GET",
            &format!("/entries/{}", draft["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reread}");
        assert_eq!(reread["draft"], draft["draft"]);
        server.abort();
    }
}

#[sqlx::test]
async fn legacy_assistant_task_does_not_switch_models(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (calls, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let (draft, _, _) = existing_example(&state, actor).await;
    let id = start_job(&state, actor, &draft).await;
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET model=$2 WHERE id=$1")
        .bind(id)
        .bind("opencode/opencode/deepseek-v4.1-flash-free")
        .execute(&pool)
        .await
        .unwrap();
    assert!(run_once(&state).await.unwrap());
    assert!(calls.lock().unwrap().is_empty());
    let (status, _) = task_request(
        &state,
        actor,
        &draft,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":draft["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    server.abort();
}

#[sqlx::test]
async fn new_start_never_replays_an_incompatible_legacy_active_task(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (calls, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let entry = create(&state, actor).await;
    let old = start_job(&state, actor, &entry).await;
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET model='legacy',status='needs_review' WHERE id=$1")
        .bind(old).execute(&pool).await.unwrap();
    let (_, latest) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(latest["task"]["status"], "needs_attention");
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='queued' WHERE id=$1")
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();
    assert_ne!(start_job(&state, actor, &entry).await, old);
    assert!(calls.lock().unwrap().is_empty());
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_resume_and_save_examples_once_without_browser_polling(pool: PgPool) {
    use super::publications::full_call;
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (calls, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let (entry, existing_id, _) = existing_example(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    // A killed worker's expired claim can be reclaimed; same stored wire/run.
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET next_run_at=clock_timestamp(),lease_id=$2,lease_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(id).bind(Uuid::now_v7()).execute(&pool).await.unwrap();
    assert!(run_once(&state.clone()).await.unwrap());
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0]["scope"]["examples"],
            json!(["Put the cup in the centre."])
        );
        assert_eq!(
            calls[0]["scope"]["example_sense_hints"],
            json!([{"example":0,"senses":[0]}])
        );
        assert_eq!(calls[0], calls[1]);
    }
    due(&pool, id).await;
    assert!(run_once(&state.clone()).await.unwrap());
    let (_, task) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(task["task"]["status"], "queued", "{task}");
    assert_eq!(task["task"]["stage"], "audio", "{task}");
    assert_eq!(task["task"]["base_revision"], 3);
    assert_eq!(task["task"]["audio_total"], 2);
    let (status, saved) = full_call(
        &state,
        actor,
        "GET",
        &format!("/entries/{}", entry["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["revision"], 3);
    assert_eq!(
        saved["draft"]["senses"][0]["id"],
        entry["draft"]["senses"][0]["id"]
    );
    assert_eq!(
        saved["draft"]["senses"][0]["definitions"],
        entry["draft"]["senses"][0]["definitions"]
    );
    assert_eq!(saved["draft"]["senses"].as_array().unwrap().len(), 2);
    assert_eq!(
        saved["draft"]["senses"][0]["sentence_ids"],
        json!([existing_id])
    );
    let new_id = &saved["draft"]["senses"][1]["sentence_ids"][0];
    let rows = saved["sentence_resources"].as_array().unwrap();
    let original = rows.iter().find(|v| v["id"] == json!(existing_id)).unwrap();
    let generated = rows.iter().find(|v| &v["id"] == new_id).unwrap();
    assert_eq!(
        original["draft"]["variants"][0]["translations"][0]["content"]["text"],
        "把杯子放在中间。"
    );
    assert_eq!(
        generated["draft"]["variants"][0]["translations"][0]["content"]["text"],
        "活动中心提供晚课。"
    );
    assert_eq!(generated["draft"]["variants"].as_array().unwrap().len(), 1);
    assert_eq!(
        saved["draft"]["form_editor"]["pos"][0]["forms"][0]["form_type"],
        "base"
    );
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_reject_concurrent_sentence_writes_and_retry_on_current_basis(
    pool: PgPool,
) {
    use super::publications::full_call;
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (_, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let (entry, example, mut variant) = existing_example(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    due(&pool, id).await;
    assert!(run_once(&state).await.unwrap());
    variant["content"]["text"] = json!("Keep the signed note in the centre.");
    let (status,saved)=full_call(&state,actor,"PUT",&format!("/sentences/{example}"),json!({"expected_revision":1,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":variant})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    due(&pool, id).await;
    assert!(run_once(&state).await.unwrap());
    let (_, view) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(view["task"]["status"], "conflict");
    assert_eq!(view["task"]["base_revision"], 2);
    let cmd = json!({"request_id":Uuid::now_v7(),"base_revision":2});
    let retry = format!("/assistant-tasks/{id}/retry");
    let (status, resumed) = task_request(&state, actor, &entry, &retry, "POST", cmd.clone()).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["task_id"], json!(id));
    assert_eq!(resumed["status"], "queued");
    assert_eq!(
        task_request(&state, actor, &entry, &retry, "POST", cmd)
            .await
            .1,
        resumed
    );
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_do_not_save_when_done_contains_failed_steps(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (_, server) = fake_agent(&mut state, FakeOutcome::Failed).await;
    let (entry, _, _) = existing_example(&state, actor).await;
    start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    assert!(!run_once(&state).await.unwrap());
    let (_, view) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(view["task"]["status"], "failed", "{view}");
    assert_eq!(view["task"]["base_revision"], 2);
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_retry_resumes_the_run_after_a_lost_response(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (calls, server) = fake_agent(&mut state, FakeOutcome::LostResponse).await;
    let entry = create(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    let (_, latest) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(latest["task"]["status"], "failed");
    let (status, _) = task_request(
        &state,
        actor,
        &entry,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":entry["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(run_once(&state).await.unwrap());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    server.abort();
}

async fn save_draft_for_retry(state: &AppState, actor: Uuid, entry: &Value, draft: Value) -> Value {
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());
    let (status, updated) = super::publications::full_call(
        state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":entry["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_ne!(updated["revision"], entry["revision"]);
    updated
}

#[sqlx::test]
async fn assistant_lost_response_cannot_switch_run_after_resave(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool);
    let (calls, server) = fake_agent(&mut state, FakeOutcome::LostResponse).await;
    let entry = create(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    let saved = save_draft_for_retry(&state, actor, &entry, entry["draft"].clone()).await;
    let (status, error) = task_request(
        &state,
        actor,
        &saved,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":saved["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(!run_once(&state).await.unwrap());
    assert_eq!(calls.lock().unwrap().len(), 1);
    server.abort();
}

#[sqlx::test]
async fn assistant_unknown_run_cannot_be_replaced_even_if_draft_changes_and_returns(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool);
    let (calls, server) = fake_agent(&mut state, FakeOutcome::UnknownGeneration).await;
    let entry = create(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    let original = entry["draft"].clone();
    let mut different = original.clone();
    different["headword"] = json!("color");
    let changed = save_draft_for_retry(&state, actor, &entry, different).await;
    let (status, error) = task_request(
        &state,
        actor,
        &changed,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":changed["revision"]}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "unknown A must not be erased by B: {error}"
    );
    let restored = save_draft_for_retry(&state, actor, &changed, original).await;
    let (status, error) = task_request(
        &state,
        actor,
        &restored,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":restored["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(!run_once(&state).await.unwrap());
    assert_eq!(calls.lock().unwrap().len(), 1);
    server.abort();
}

#[sqlx::test]
async fn assistant_input_limit_cannot_start_another_run_after_draft_edit(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool);
    let (calls, server) = fake_agent(&mut state, FakeOutcome::InputLimit).await;
    let (entry, _, _) = existing_example(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    let (_, latest) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(
        latest["task"]["issues"][0]["field"], "assistant_input_limit",
        "{latest}"
    );
    let mut draft = entry["draft"].clone();
    draft["headword"] = json!("color");
    let saved = save_draft_for_retry(&state, actor, &entry, draft).await;
    let (status, error) = task_request(
        &state,
        actor,
        &saved,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":saved["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(!run_once(&state).await.unwrap());
    assert_eq!(calls.lock().unwrap().len(), 1);
    server.abort();
}

#[sqlx::test]
async fn assistant_budget_exhaustion_preserves_run_and_refuses_retry(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (calls, server) = fake_agent(&mut state, FakeOutcome::BudgetExhausted).await;
    let entry = create(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    let (status, error) = task_request(
        &state,
        actor,
        &entry,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":entry["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    let (_, latest) = task_request(
        &state,
        actor,
        &entry,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(
        latest["task"]["issues"][0]["field"], "assistant_budget_exhausted",
        "{latest}"
    );
    let stored: (Uuid, bool) = sqlx::query_as("SELECT run_id,agent_result IS NOT NULL FROM lexicon_next.entry_assistant_tasks WHERE id=$1")
        .bind(id).fetch_one(&pool).await.unwrap();
    assert!(!run_once(&state).await.unwrap());
    let requests = calls.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(json!(stored.0), requests[0]["scope"]["run_id"]);
    assert!(stored.1);
    server.abort();
}

#[sqlx::test]
async fn assistant_unknown_result_cannot_restart_same_paid_input(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool);
    let (calls, server) = fake_agent(&mut state, FakeOutcome::UnknownGeneration).await;
    let entry = create(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    let (status, _) = task_request(
        &state,
        actor,
        &entry,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":entry["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());
    let (status, saved) = super::publications::full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":entry["revision"], "draft":entry["draft"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_ne!(entry["revision"], saved["revision"]);
    let (status, error) = task_request(
        &state,
        actor,
        &saved,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":saved["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(calls.lock().unwrap().len(), 1);
    server.abort();
}

#[sqlx::test]
async fn assistant_untrusted_conflict_can_only_retry_the_original_run(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    for case in 0..5 {
        let mut state = AppState::for_test(pool.clone());
        let (calls, server) = fake_agent(&mut state, FakeOutcome::UntrustedConflict(case)).await;
        let entry = create(&state, actor).await;
        let id = start_job(&state, actor, &entry).await;
        assert!(run_once(&state).await.unwrap());
        let (_, latest) = task_request(
            &state,
            actor,
            &entry,
            "/assistant-tasks/latest",
            "GET",
            Value::Null,
        )
        .await;
        assert_eq!(latest["task"]["status"], "failed", "case {case}: {latest}");
        let (status, receipt) = task_request(
            &state,
            actor,
            &entry,
            &format!("/assistant-tasks/{id}/retry"),
            "POST",
            json!({"request_id":Uuid::now_v7(),"base_revision":entry["revision"]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "case {case}: {receipt}");
        assert!(run_once(&state).await.unwrap());
        {
            let requests = calls.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0], requests[1]);
        }
        sqlx::query(
            "UPDATE lexicon_next.entry_assistant_tasks SET next_run_at='infinity' WHERE id=$1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        server.abort();
    }
}

#[sqlx::test]
async fn assistant_tasks_requires_new_task_after_agent_rejects_run_scope(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool);
    let (calls, server) = fake_agent(&mut state, FakeOutcome::ScopeChanged).await;
    let entry = create(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    let (status, _) = task_request(
        &state,
        actor,
        &entry,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":entry["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_ne!(start_job(&state, actor, &entry).await, id);
    assert!(run_once(&state).await.unwrap());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0]["scope"]["run_id"], calls[1]["scope"]["run_id"]);
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_reject_even_a_finished_older_task_on_retry(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool);
    let (_, server) = fake_agent(&mut state, FakeOutcome::Failed).await;
    let entry = create(&state, actor).await;
    let old = start_job(&state, actor, &entry).await;
    assert!(run_once(&state).await.unwrap());
    assert_ne!(start_job(&state, actor, &entry).await, old);
    assert!(run_once(&state).await.unwrap());
    let (status, _) = task_request(
        &state,
        actor,
        &entry,
        &format!("/assistant-tasks/{old}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":entry["revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_fills_an_empty_entry_in_the_selected_example_locale(pool: PgPool) {
    use super::publications::full_call;
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (calls, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let entry = create(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    for _ in 0..3 {
        due(&pool, id).await;
        assert!(run_once(&state).await.unwrap());
    }
    let (_, saved) = full_call(
        &state,
        actor,
        "GET",
        &format!("/entries/{}", entry["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(saved["revision"], 2, "{saved}");
    assert_eq!(saved["draft"]["senses"].as_array().unwrap().len(), 1);
    let sense = &saved["draft"]["senses"][0];
    let grammar = &saved["draft"]["grammar_structures"][0];
    assert_eq!(sense["sub_pos"], "N-COUNT");
    assert_eq!(grammar["sub_pos"], "N-COUNT");
    assert_eq!(grammar["variants"][0]["locale"], "en-GB");
    assert_eq!(grammar["variants"][1]["locale"], "en-US");
    assert_eq!(
        grammar["variants"][1]["content"]["text"],
        "a center for + noun"
    );
    let definitions = sense["definitions"].as_array().unwrap();
    assert!(
        definitions
            .iter()
            .any(|row| row["locale"] == "en" && row["text"] == "a place for an activity")
    );
    assert!(definitions.iter().any(|row| row["locale"] == "zh-Hans"));
    assert!(
        definitions
            .iter()
            .all(|row| row["grammar_structure_id"] == grammar["id"])
    );
    assert!(
        calls.lock().unwrap()[0]["scope"]["grammar_sub_pos"]["noun"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["code"] == "N-COUNT")
    );
    let variants = saved["sentence_resources"][0]["draft"]["variants"]
        .as_array()
        .unwrap();
    assert_eq!(variants.len(), 1);
    assert_eq!(variants[0]["locale"], "en-GB");
    assert_eq!(
        variants[0]["translations"][0]["content"]["text"],
        "活动中心提供晚课。"
    );
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_keep_manual_regions_and_reject_incompatible_grammar(pool: PgPool) {
    use super::publications::full_call;
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (_, server) = fake_agent(&mut state, FakeOutcome::Regional).await;
    let entry = create(&state, actor).await;
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());
    let mut original = draft();
    original["senses"][0]["definitions"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    original["senses"][0]["definitions"][0]["grammar_unbound"] = json!(true);
    let (status, entry) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":1,"draft":original}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{entry}");
    let id = start_job(&state, actor, &entry).await;
    for _ in 0..3 {
        due(&pool, id).await;
        assert!(run_once(&state).await.unwrap());
    }
    let (status, saved) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let senses = saved["draft"]["senses"].as_array().unwrap();
    assert_eq!(senses.len(), 2);
    let definitions = senses[0]["definitions"].as_array().unwrap();
    let original_gb = entry["draft"]["senses"][0]["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["locale"] == "en-GB")
        .unwrap();
    assert!(definitions.contains(original_gb));
    let us = definitions
        .iter()
        .find(|row| row["locale"] == "en-US")
        .unwrap();
    assert_eq!(us["text"], "the middle part of a place");
    let structures = saved["draft"]["grammar_structures"].as_array().unwrap();
    assert_eq!(structures.len(), 1);
    assert_eq!(senses[0]["sub_pos"], "N-COUNT");
    let variants = structures[0]["variants"].as_array().unwrap();
    assert_eq!(variants.len(), 1);
    assert_eq!(variants[0]["locale"], "en-GB");
    assert_eq!(us["grammar_structure_id"], structures[0]["id"]);
    let chinese = definitions
        .iter()
        .find(|row| row["locale"] == "zh-Hans")
        .unwrap();
    assert_eq!(chinese["text"], "某物的中心位置");
    assert_eq!(chinese["grammar_structure_id"], structures[0]["id"]);
    assert!(senses[1]["sub_pos"].is_null());
    assert!(
        senses[1]["definitions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["locale"] != "en-US" && row["grammar_structure_id"].is_null())
    );
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_migration_round_trip_leaves_word_drafts_intact(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    enable(&mut state);
    let (entry, _, _) = existing_example(&state, actor).await;
    start_job(&state, actor, &entry).await;
    sqlx::raw_sql(include_str!(
        "../../migrations/20261209123000_next_entry_assistant_audio.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261209121500_next_entry_assistant_tasks.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let restored = super::publications::full_call(
        &state,
        actor,
        "GET",
        &format!("/entries/{}", entry["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(restored.0, StatusCode::OK, "{}", restored.1);
    assert_eq!(restored.1["draft"], entry["draft"]);
    sqlx::raw_sql(include_str!(
        "../../migrations/20261209121500_next_entry_assistant_tasks.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261209123000_next_entry_assistant_audio.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        task_request(
            &state,
            actor,
            &entry,
            "/assistant-tasks/latest",
            "GET",
            Value::Null
        )
        .await
        .1,
        json!({"task":null})
    );
}

#[sqlx::test]
async fn assistant_tasks_ambiguous_meaning_never_reuses_either_existing_id(pool: PgPool) {
    use super::publications::full_call;
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (_, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let entry = create(&state, actor).await;
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());
    let mut draft = draft();
    let mut first = draft["senses"][0].clone();
    first["definitions"][2]["text"] = json!("公共活动中心");
    let mut second = first.clone();
    second["id"] = json!(Uuid::now_v7());
    for field in ["definitions", "equivalents"] {
        for item in second[field].as_array_mut().unwrap() {
            item["id"] = json!(Uuid::now_v7());
        }
    }
    second["definitions"][0]["text"] = json!("A community facility for education.");
    draft["senses"] = json!([first, second]);
    let (status, entry) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":1,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{entry}");
    let id = start_job(&state, actor, &entry).await;
    for _ in 0..3 {
        due(&pool, id).await;
        assert!(run_once(&state).await.unwrap());
    }
    let (_, saved) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(saved["revision"], 3, "{saved}");
    assert_eq!(saved["draft"]["senses"], entry["draft"]["senses"]);
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_cannot_save_even_word_fields_after_sentence_access_is_revoked(
    pool: PgPool,
) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (_, server) = fake_agent(&mut state, FakeOutcome::FieldsOnly).await;
    let (entry, _, _) = existing_example(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    for _ in 0..2 {
        due(&pool, id).await;
        assert!(run_once(&state).await.unwrap());
    }
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.access'").bind(actor).execute(&pool).await.unwrap();
    due(&pool, id).await;
    assert!(run_once(&state).await.unwrap());
    let (status, rev): (String, i64) = sqlx::query_as(
        "SELECT status,base_revision FROM lexicon_next.entry_assistant_tasks WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((status.as_str(), rev), ("failed", 2));
    server.abort();
}

#[sqlx::test]
async fn assistant_tasks_same_basis_retry_keeps_the_saved_plan_and_run(pool: PgPool) {
    let actor = admin(&pool, GRANTS).await;
    let mut state = AppState::for_test(pool.clone());
    let (calls, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let (entry, _, _) = existing_example(&state, actor).await;
    let id = start_job(&state, actor, &entry).await;
    for _ in 0..2 {
        due(&pool, id).await;
        assert!(run_once(&state).await.unwrap());
    }
    // Simulate a transient save-step failure after the complete Agent plan was checkpointed.
    let (old_run,old_plan):(Uuid,Value)=sqlx::query_as("UPDATE lexicon_next.entry_assistant_tasks SET status='failed' WHERE id=$1 RETURNING run_id,save_plan").bind(id).fetch_one(&pool).await.unwrap();
    let (code, resumed) = task_request(
        &state,
        actor,
        &entry,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":2}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["stage"], "save");
    let (run, plan): (Uuid, Value) = sqlx::query_as(
        "SELECT run_id,save_plan FROM lexicon_next.entry_assistant_tasks WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((run, plan), (old_run, old_plan));
    due(&pool, id).await;
    assert!(run_once(&state).await.unwrap());
    assert_eq!(calls.lock().unwrap().len(), 2);
    server.abort();
}

pub(crate) fn enable(state: &mut AppState) {
    state.lexicon_next_entry_assistant_enabled = true;
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: "http://127.0.0.1:1".into(),
        outbound_token: "test-".repeat(8),
        client: reqwest::Client::new(),
    }));
}

#[sqlx::test]
async fn blocked_generation_allows_another_save_but_no_second_dispatch(pool: PgPool) {
    use std::time::Duration;
    use tokio::time::timeout;
    use tsz_rust::lexicon_next::assistant_tasks::run_until_stopped;
    let mut state = AppState::for_test(pool.clone());
    let actor = admin(&pool, GRANTS).await;
    let (calls, server) = fake_agent(&mut state, FakeOutcome::Draft).await;
    let (entry, _, _) = existing_example(&state, actor).await;
    let save = start_job(&state, actor, &entry).await;
    for _ in 0..2 {
        due(&pool, save).await;
        assert!(run_once(&state).await.unwrap());
    }
    assert_eq!(calls.lock().unwrap().len(), 2);
    server.abort();
    let prepared=sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET next_run_at=now()+interval '1 hour' WHERE id=$1 AND stage='save' AND save_plan IS NOT NULL")
        .bind(save).execute(&pool).await.unwrap();
    assert_eq!(prepared.rows_affected(), 1);
    // Keep the Agent socket open until shutdown. Only a database-only step may pass it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        outbound_token: "fixture-".repeat(5),
        client: reqwest::Client::new(),
    }));
    let slow = create(&state, actor).await;
    start_job(&state, actor, &slow).await;
    let (tx, rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(run_until_stopped(state.clone(), rx));
    let (socket, _) = timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let queued = start_job(&state, actor, &create(&state, actor).await).await;
    due(&pool, save).await;
    let landed = timeout(Duration::from_secs(3), async {
        loop {
            let stage: String = sqlx::query_scalar(
                "SELECT stage FROM lexicon_next.entry_assistant_tasks WHERE id=$1",
            )
            .bind(save)
            .fetch_one(&pool)
            .await
            .unwrap();
            if stage == "audio" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    tx.send(true).unwrap();
    assert!(!worker.is_finished());
    drop(socket);
    drop(listener);
    timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    landed.expect("short save blocked behind Agent");
    let (status, read) = super::publications::full_call(
        &state,
        actor,
        "GET",
        &format!("/entries/{}", entry["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["revision"], 3);
    let idle:bool=sqlx::query_scalar("SELECT status='queued' AND lease_id IS NULL AND agent_request IS NULL FROM lexicon_next.entry_assistant_tasks WHERE id=$1")
        .bind(queued).fetch_one(&pool).await.unwrap();
    assert!(idle);
}
