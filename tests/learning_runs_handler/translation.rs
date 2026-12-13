use crate::{account_deletion_support, learning_tasks_support, wordlists_support};
use axum::{Json, Router, body::Body, http::Request, routing::post};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{Notify, Semaphore};
use tower::ServiceExt;
use tsz_rust::{auth::extract::AuthUser, state::AppState};
use uuid::Uuid;

const CAPS: &str = "practice-config-v1,mastery-v1,translation-v1,choice-v1,strict-choice-v1,wordlist-spelling-v1,choice-en-to-zh-v1,multi-select-v1,mixed-follow-along-v1";
const REFERENCE: &str = "Centre the picture on the wall.";
const PROMPT: &str = "把画放在墙面正中央。";
const PARAPHRASE: &str = "Put the picture in the middle of the wall.";
const NOUN: &str = "Put the picture in the centre of the wall.";
const REVERSED: &str = "Centre the wall on the picture.";
const NEGATED: &str = "Don't centre the picture on the wall.";

async fn api(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", auth.security_version)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-tsz-learning-capabilities", CAPS)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    (status, value)
}

async fn ok(state: &AppState, auth: &AuthUser, method: &str, path: &str, body: Value) -> Value {
    let (status, result) = api(state, auth, method, path, body).await;
    assert_eq!(status, 200, "{method} {path} {result}");
    result
}

async fn published_entry(pool: &PgPool, state: &AppState, first_reference: &str) -> Uuid {
    published_entry_with_gloss(pool, state, first_reference, "将某物置于中央").await
}
async fn published_entry_with_gloss(
    pool: &PgPool,
    state: &AppState,
    first_reference: &str,
    gloss: &str,
) -> Uuid {
    let actor = wordlists_support::admin(pool).await;
    use wordlists_support::next::{command, form_editor};
    let entry = command(
        state,
        actor,
        "POST",
        "/entries",
        json!({"target_language":"en","kind":"word","headword":"centre"}),
    )
    .await;
    let id: Uuid = serde_json::from_value(entry["id"].clone()).unwrap();
    let path = format!("/entries/{id}");
    let sense = Uuid::now_v7();
    let group = Uuid::now_v7();
    let sub: String = sqlx::query_scalar("SELECT s.code FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id WHERE p.code='verb' ORDER BY s.code LIMIT 1")
        .fetch_one(pool).await.unwrap();
    let mut editor = form_editor("centre", "center");
    editor["pos"][0]["pos"] = json!("verb");
    let ids = [Uuid::now_v7(), Uuid::now_v7()];
    let mut draft = json!({
        "schema_version": 1, "headword": "centre", "forms": [], "form_editor": editor,
        "grammar_structures": [],
        "sense_groups": [{"id":group,"name_zh":"放在中央","name_en":"put in the centre"}],
        "senses": [{
            "id":sense,"part_of_speech":"verb","sub_pos":sub,"sense_group_id":group,"level":"A1",
            "sentence_ids":[],
            "definitions":[
                {"id":Uuid::now_v7(),"locale":"zh-Hans","level":"A1","grammar_unbound":true,"style":"definition","text":gloss},
                {"id":Uuid::now_v7(),"locale":"en","level":"A1","grammar_unbound":true,"style":"definition","text":"to put something in the centre"}
            ],
            "equivalents":[{"id":Uuid::now_v7(),"locale":"zh-Hans","text":"置于中央"}]
        }]
    });
    let with_form = command(
        state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":entry["revision"],"draft":draft}),
    )
    .await;
    draft["senses"][0]["sentence_ids"] = json!(ids);
    let changes: Vec<_> = [(first_reference, PROMPT), ("Centre the logo on the page.", "把标志放在页面正中央。")]
        .into_iter().zip(ids)
        .map(|((english, chinese), sentence_id)| {
            let mut change = json!({
            "id":sentence_id,"target_locale":"en-GB","medium_locale":"zh-Hans",
            "variant":{
                "id":Uuid::now_v7(),"locale":"en-GB","level":"A1",
                "content":{"version":2,"text":english,"annotations":[]},
                "translations":[
                    {"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency","content":{"version":2,"text":chinese,"annotations":[]}},
                    {"id":Uuid::now_v7(),"locale":"zh-Hans","style":"word_for_word","content":{"version":2,"text":"把画放在桌面正中央。","annotations":[]}}
                ]
            }
            });
            if english.starts_with("Centre ") {
                let form = &editor["pos"][0]["forms"][0];
                change["variant"]["associations"] = json!([{
                    "id":Uuid::now_v7(),"source_dialect":"uk",
                    "source_segments":[{"start":0,"end":6,"surface":"Centre"}],
                    "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":id,
                        "target_pos_id":editor["pos"][0]["pos_id"],"target_base_form_id":form["id"],
                        "target_form_id":form["id"],"target_sense_id":sense,
                        "target_variant_id":form["regional_bindings"]["uk"]["id"],"target_dialect":"uk"}
                }]);
            }
            change
        }).collect();
    let saved = command(
        state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":with_form["revision"],"draft":draft,"sentence_changes":changes}),
    )
    .await;
    let preview = command(
        state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        json!({"base_revision":saved["revision"],"base_lifecycle_revision":1}),
    )
    .await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    let publication = command(state, actor, "POST", &format!("{path}/publications"),
        json!({"request_id":Uuid::now_v7(),"base_revision":saved["revision"],"base_lifecycle_revision":1,"preview_token":preview["preview_token"]})).await;
    command(state, actor, "PUT", &format!("{path}/assessment"),
        json!({"publication_id":publication["id"],"lifecycle_revision":publication["lifecycle_revision"],"expected_version":0,"approved":true})).await;
    id
}

async fn start_translation(
    state: &AppState,
    auth: &AuthUser,
    list: Value,
    mode: &str,
) -> (Value, Value) {
    let plans = "/api/v1/me/learning-plans";
    let mut input = json!({
        "task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null,
        "translation_mode":mode,"practice_mode":"mastery_v1"
    });
    let preview = ok(
        state,
        auth,
        "POST",
        &format!("{plans}/preview"),
        input.clone(),
    )
    .await;
    assert_eq!(preview["translation_count"], 1, "{preview}");
    assert_eq!(preview["can_create"], true, "{preview}");
    input["name"] = json!("例句翻译");
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let plan = ok(state, auth, "POST", plans, input).await;
    assert!(
        plan["question_types"]
            .as_array()
            .unwrap()
            .contains(&json!("translation_zh_to_en"))
    );
    let path = format!("{plans}/{}/runs", plan["task"]["id"].as_str().unwrap());
    let run = ok(
        state,
        auth,
        "POST",
        &path,
        learning_tasks_support::start_body(None),
    )
    .await;
    (plan, run)
}

fn completion(meaning: &str, usage: &str, evidence: &str, target: Option<&str>) -> Json<Value> {
    Json(json!({"choices":[{"message":{"content":json!({
        "meaning":meaning,"target_usage":usage,"meaning_evidence":evidence,"target_evidence":target,"comment":null
    }).to_string()}}]}))
}

fn material(payload: &Value) -> Value {
    serde_json::from_str(payload["messages"][1]["content"].as_str().unwrap()).unwrap()
}

fn step(action: &str, answer: Option<&str>) -> Value {
    let mut input = json!({"action":action,"idempotency_key":Uuid::now_v7()});
    if let Some(answer) = answer {
        input["answer"] = json!(answer);
    }
    input
}

async fn examiner(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/review", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

async fn direct_translation_list(pool: &PgPool) -> (AppState, AuthUser, Value) {
    let (state, auth, _) = learning_tasks_support::setup(pool).await;
    let state = state.with_translation_reviewer_for_test("http://127.0.0.1:9/review");
    let entry = published_entry(pool, &state, REFERENCE).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        json!({
            "idempotency_key":Uuid::now_v7(),"name":"翻译续练",
            "items":[
                {"entry_id":entry,"private_note":""},
                {"item_id":Uuid::now_v7(),"custom_word":{"word":"bird","definition":"鸟"},"private_note":""}
            ]
        }),
    )
    .await;
    (state, auth, list["id"].clone())
}

async fn create_direct_plan(
    state: &AppState,
    auth: &AuthUser,
    preview: Value,
    reuse: bool,
) -> Value {
    let mut input = preview.clone();
    if input.get("reuse_active").is_none() && reuse {
        input["reuse_active"] = json!(true);
    }
    let shown = ok(
        state,
        auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview,
    )
    .await;
    assert_eq!(shown["can_create"], true, "{shown}");
    input["name"] = json!("词表练习");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = shown["preview_fingerprint"].clone();
    ok(state, auth, "POST", "/api/v1/me/learning-plans", input).await
}

#[sqlx::test]
async fn pure_spelling_does_not_resume_an_unfinished_translation_run(pool: PgPool) {
    let (state, auth, list) = direct_translation_list(&pool).await;
    let base = json!({
        "task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,
        "schedule":null,"practice_mode":"mastery_v1"
    });
    let mut translation = base.clone();
    translation["translation_mode"] = json!("only_v1");
    let first = create_direct_plan(&state, &auth, translation, true).await;
    let run = ok(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            first["task"]["id"].as_str().unwrap()
        ),
        learning_tasks_support::start_body(None),
    )
    .await;
    let page = ok(
        &state,
        &auth,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert!(page["items"][0]["translation"].is_object());

    let mut spelling = base;
    spelling["question_type"] = json!("form_spelling_zh_to_en");
    spelling["reuse_active"] = json!(true);
    let second = create_direct_plan(&state, &auth, spelling, true).await;
    assert_ne!(second["task"]["id"], first["task"]["id"], "{second}");
}

#[sqlx::test]
async fn direct_spelling_with_translation_resumes_the_same_run(pool: PgPool) {
    let (state, auth, list) = direct_translation_list(&pool).await;
    let input = json!({
        "task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null,
        "practice_mode":"mastery_v1","question_type":"form_spelling_zh_to_en",
        "translation_mode":"mixed_v1","reuse_active":true
    });
    let first = create_direct_plan(&state, &auth, input.clone(), true).await;
    let run = ok(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            first["task"]["id"].as_str().unwrap()
        ),
        learning_tasks_support::start_body(None),
    )
    .await;
    let questions_path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = ok(&state, &auth, "GET", &questions_path, Value::Null).await;
    let first_question = &page["items"][0];
    assert!(
        first_question["translation"].is_object(),
        "{first_question}"
    );
    let answered = ok(
        &state,
        &auth,
        "POST",
        &format!(
            "{questions_path}/{}/translation",
            first_question["id"].as_str().unwrap()
        ),
        step("submit", Some(REFERENCE)),
    )
    .await;
    assert_eq!(answered["run"]["answered_count"], 1);
    let resumed = create_direct_plan(&state, &auth, input, true).await;
    assert_eq!(resumed["task"]["id"], first["task"]["id"]);
    assert_eq!(resumed["current_run"]["id"], run["id"]);
    assert_eq!(resumed["current_run"]["answered_count"], 1);
}

#[sqlx::test]
async fn go_decision_grades_meaning_and_target_usage_independently(pool: PgPool) {
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(|Json(payload): Json<Value>| async move {
            let state = payload["state"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok());
            if payload["model"] != "gemini-decision-1"
                || payload.get("messages").is_some()
                || payload["questions"]["meaning"]["type"] != "choice"
                || payload["questions"]["target_usage"]["type"] != "choice"
                || !state.is_some_and(|state| {
                    state["chinese"] == PROMPT
                        && state["english_reference"] == REFERENCE
                        && state["student_answer"] == PARAPHRASE
                })
            {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(json!({"error": "expected a System One request"})),
                );
            }
            (
                axum::http::StatusCode::OK,
                Json(json!({"answers": {
                    "meaning": {"type":"choice","choice":"correct","confidence":0.688},
                    "target_usage": {"type":"choice","choice":"needs_work","confidence":0.98}
                }})),
            )
        }),
    ))
    .await;
    let state = state.with_go_translation_reviewer_for_test(&url);
    // The gloss gives away the spelling but the translation prompt does not.
    let gloss = "将某物置于中央（centre）";
    let entry = published_entry_with_gloss(&pool, &state, REFERENCE, gloss).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let path = format!(
        "/api/v1/me/wordlists/{}/learning-progress",
        list["id"].as_str().unwrap()
    );
    let initial = ok(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(
        initial["items"][0]["units"],
        json!([{"definition":gloss,"results":[]}])
    );
    let (_, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
    let questions = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
    let route = format!(
        "{questions}/{}/translation",
        page["items"][0]["id"].as_str().unwrap()
    );
    let first = ok(
        &state,
        &auth,
        "POST",
        &route,
        step("submit", Some(PARAPHRASE)),
    )
    .await;
    let translation = &first["question"]["translation"];
    assert_eq!(translation["stage"], "rewrite", "{translation}");
    assert_eq!(translation["first_assessment"]["meaning"], "correct");
    assert_eq!(
        translation["first_assessment"]["target_usage"],
        "needs_work"
    );
    let result = ok(&state, &auth, "POST", &route, step("reveal", None)).await;
    assert_eq!(result["run"]["correct_count"], 1);
    server.abort();
    let progress = ok(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(
        progress["items"][0]["units"],
        json!([{"definition":gloss,"results":[{"question_type":"translation","answered":1,"graded":1,"correct":1}]}])
    );
}

#[sqlx::test]
async fn opencode_falls_back_in_cost_order_and_skips_unavailable_models(pool: PgPool) {
    use axum::{
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
    };
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let backup_requests = Arc::new(AtomicUsize::new(0));
    let (url, server) = examiner(Router::new().route(
        "/review",
        post({
            let calls = calls.clone();
            let backup_requests = backup_requests.clone();
            move |headers: HeaderMap, Json(body): Json<Value>| {
                let calls = calls.clone();
                let backup_requests = backup_requests.clone();
                async move {
                    let model = body["model"].as_str().unwrap();
                    calls.lock().unwrap().push(model.to_owned());
                    match model {
                        "jev-1.13-free" => StatusCode::FORBIDDEN.into_response(),
                        "gemini-decision-1" => Json(json!({"answers":{}})).into_response(),
                        "glm-5.3-flash" => {
                            assert_eq!(material(&body)["student_answer"], PARAPHRASE);
                            assert!(headers.get("x-opencode-session").is_some());
                            if backup_requests.fetch_add(1, Ordering::SeqCst) < 2 {
                                completion(
                                    "correct",
                                    "needs_work",
                                    "in the middle of the wall",
                                    None,
                                )
                                .into_response()
                            } else {
                                StatusCode::SERVICE_UNAVAILABLE.into_response()
                            }
                        }
                        _ => panic!("unexpected model"),
                    }
                }
            }
        }),
    ))
    .await;
    let state = state.with_opencode_translation_pool_for_test(
        &url,
        "go-decision:gemini-decision-1,free-decision:jev-1.13-free,go-chat:glm-5.3-flash",
    );
    let entry = published_entry(&pool, &state, REFERENCE).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    for stage in ["rewrite", "rewrite", "review"] {
        let (_, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
        let questions = format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        );
        let result = ok(&state, &auth, "GET", &questions, Value::Null).await;
        let route = format!(
            "{questions}/{}/translation",
            result["items"][0]["id"].as_str().unwrap()
        );
        let receipt = ok(
            &state,
            &auth,
            "POST",
            &route,
            step("submit", Some(PARAPHRASE)),
        )
        .await;
        let translation = &receipt["question"]["translation"];
        assert_eq!(translation["stage"], stage, "{translation}");
        if stage == "rewrite" {
            assert_eq!(translation["first_assessment"]["meaning"], "correct");
            assert_eq!(
                translation["first_assessment"]["target_usage"],
                "needs_work"
            );
        } else {
            assert_eq!(
                api(&state, &auth, "POST", &route, step("retry", None))
                    .await
                    .0,
                503
            );
            let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
            assert_eq!(page["items"][0]["translation"]["can_retry"], true);
        }
    }
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "jev-1.13-free",
            "gemini-decision-1",
            "glm-5.3-flash",
            "glm-5.3-flash",
            "glm-5.3-flash"
        ]
    );
    server.abort();
}

#[sqlx::test]
async fn opencode_leaves_time_for_a_healthy_backup_after_two_timeouts(pool: PgPool) {
    use std::time::Duration;
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(|Json(body): Json<Value>| async move {
            if body["model"] == "glm-5.3-flash" {
                tokio::time::sleep(Duration::from_millis(1250)).await;
                return completion("correct", "needs_work", "in the middle of the wall", None);
            }
            tokio::time::sleep(Duration::from_secs(4)).await;
            Json(json!({"answers":{}}))
        }),
    ))
    .await;
    let state = state.with_opencode_translation_pool_for_test(
        &url,
        "free-decision:jev-1.13-free,go-decision:gemini-decision-1,go-chat:glm-5.3-flash",
    );
    let entry = published_entry(&pool, &state, REFERENCE).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let (_, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
    let questions = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
    let route = format!(
        "{questions}/{}/translation",
        page["items"][0]["id"].as_str().unwrap()
    );
    let receipt = ok(
        &state,
        &auth,
        "POST",
        &route,
        step("submit", Some(PARAPHRASE)),
    )
    .await;
    assert_eq!(
        receipt["question"]["translation"]["stage"], "rewrite",
        "{receipt}"
    );
    assert_eq!(
        receipt["question"]["translation"]["first_assessment"]["meaning"],
        "correct"
    );
    server.abort();
}

#[sqlx::test]
async fn an_unannotated_reference_does_not_establish_the_target_usage(pool: PgPool) {
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(material(&body)["student_answer"], NOUN);
            completion(
                "correct",
                "needs_work",
                "in the centre",
                Some("in the centre"),
            )
        }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
    let entry = published_entry(&pool, &state, NOUN).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let (_, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
    let questions = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
    let route = format!(
        "{questions}/{}/translation",
        page["items"][0]["id"].as_str().unwrap()
    );
    let receipt = ok(&state, &auth, "POST", &route, step("submit", Some(NOUN))).await;
    let translation = &receipt["question"]["translation"];
    assert_eq!(translation["stage"], "rewrite", "{translation}");
    assert_eq!(translation["first_assessment"]["meaning"], "correct");
    assert_eq!(
        translation["first_assessment"]["target_usage"],
        "needs_work"
    );
    assert_eq!(receipt["run"]["answered_count"], 0);
    server.abort();
}

#[sqlx::test]
async fn busy_translation_reviewer_leaves_the_submission_available_to_retry(pool: PgPool) {
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    let entered = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let (url, server) = examiner(Router::new().route(
        "/review",
        post({
            let entered = entered.clone();
            let release = release.clone();
            move || {
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.add_permits(1);
                    release.acquire().await.unwrap().forget();
                    completion("correct", "needs_work", "middle", None)
                }
            }
        }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
    let entry = published_entry(&pool, &state, REFERENCE).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let mut routes = Vec::new();
    for _ in 0..9 {
        let (_, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
        let questions = format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        );
        let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
        let route = format!(
            "{questions}/{}/translation",
            page["items"][0]["id"].as_str().unwrap()
        );
        routes.push((questions, route));
    }
    let (questions, route) = routes.pop().unwrap();
    let auth = Arc::new(auth);
    let in_flight: Vec<_> = routes
        .into_iter()
        .map(|(_, route)| {
            let state = state.clone();
            let auth = auth.clone();
            tokio::spawn(async move {
                ok(
                    &state,
                    &auth,
                    "POST",
                    &route,
                    step("submit", Some(PARAPHRASE)),
                )
                .await
            })
        })
        .collect();
    tokio::time::timeout(std::time::Duration::from_secs(4), entered.acquire_many(8))
        .await
        .unwrap()
        .unwrap()
        .forget();
    let attempt = step("submit", Some(PARAPHRASE));
    let (status, failure) = api(&state, &auth, "POST", &route, attempt.clone()).await;
    assert_eq!(status, 503, "{failure}");
    let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
    assert_eq!(page["items"][0]["translation"]["stage"], "answer");
    assert!(
        page["items"][0]["translation"]
            .get("first_answer")
            .is_none()
    );
    release.add_permits(9);
    for request in in_flight {
        assert_eq!(
            request.await.unwrap()["question"]["translation"]["stage"],
            "rewrite"
        );
    }
    let retried = ok(&state, &auth, "POST", &route, attempt).await;
    assert_eq!(retried["question"]["translation"]["stage"], "rewrite");
    server.abort();
}

#[sqlx::test]
async fn translation_keeps_meaning_credit_through_rewrite_and_reopens_without_an_extra_answer(
    pool: PgPool,
) {
    let (state, auth, empty_list) = learning_tasks_support::setup(&pool).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let examiner_calls = calls.clone();
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(move |Json(body): Json<Value>| {
            examiner_calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let prompt = material(&body);
                assert_eq!(prompt["chinese"], PROMPT);
                assert_eq!(prompt["part_of_speech"], "verb");
                match prompt["student_answer"].as_str().unwrap() {
                    PARAPHRASE => {
                        completion("correct", "needs_work", "in the middle of the wall", None)
                    }
                    NOUN => completion(
                        "correct",
                        "needs_work",
                        "in the centre of the wall",
                        Some("in the centre of"),
                    ),
                    REVERSED => completion(
                        "needs_work",
                        "correct",
                        "the wall on the picture",
                        Some("Centre the wall"),
                    ),
                    NEGATED => completion(
                        "needs_work",
                        "correct",
                        "Don't centre",
                        Some("centre the picture"),
                    ),
                    _ => panic!("unexpected online grading"),
                }
            }
        }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
    let empty = ok(&state, &auth, "POST", "/api/v1/me/learning-plans/preview",
        json!({"task_type":"longterm","wordlist_ids":[empty_list],"daily_question_count":null,"schedule":null,"translation_mode":"only_v1"})).await;
    assert_eq!(empty["translation_count"], 0, "{empty}");
    assert_eq!(empty["can_create"], false);
    let entry = published_entry(&pool, &state, REFERENCE).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let (plan, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
    let run_id = run["id"].as_str().unwrap();
    let questions = format!("/api/v1/me/learning-runs/{run_id}/questions");
    let open = ok(&state, &auth, "GET", &questions, Value::Null).await;
    let q = &open["items"][0];
    let question_id = q["id"].as_str().unwrap();
    let route = format!("{questions}/{question_id}/translation");
    assert_eq!(q["translation"]["stage"], "answer");
    assert_eq!(q["translation"]["clues"].as_array().unwrap().len(), 1);
    assert_eq!(q["translation"]["clues"][0]["text"], PROMPT);
    assert!(!q.to_string().contains(REFERENCE));
    assert!(q["translation"].get("target_word").is_none());
    let legacy =
        account_deletion_support::call(&state, &auth, "GET", &questions, Value::Null).await;
    assert_eq!(legacy.0, 404, "{}", legacy.1);
    let wrong_endpoint = api(
        &state,
        &auth,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(q, REFERENCE),
    )
    .await;
    assert_eq!(wrong_endpoint.0, 400, "{}", wrong_endpoint.1);

    let first = step("submit", Some(PARAPHRASE));
    let receipt = ok(&state, &auth, "POST", &route, first.clone()).await;
    assert_eq!(
        receipt["question"]["translation"]["stage"], "rewrite",
        "{receipt}"
    );
    assert_eq!(
        receipt["question"]["translation"]["first_assessment"]["meaning"],
        "correct"
    );
    assert_eq!(receipt["question"]["translation"]["target_word"], "centre");
    assert!(
        receipt["question"]["translation"]
            .get("reference")
            .is_none()
    );
    assert_eq!(receipt["run"]["answered_count"], 0);
    let reopened = ok(&state, &auth, "GET", &questions, Value::Null).await;
    assert_eq!(
        reopened["items"][0]["translation"],
        receipt["question"]["translation"]
    );
    let repeated = ok(&state, &auth, "POST", &route, first.clone()).await;
    assert_eq!(repeated["question"], receipt["question"]);
    let mut changed = first;
    changed["answer"] = json!(NEGATED);
    assert_eq!(api(&state, &auth, "POST", &route, changed).await.0, 409);
    let finished = ok(
        &state,
        &auth,
        "POST",
        &route,
        step("rewrite", Some("  centre   the picture on the wall ")),
    )
    .await;
    assert_eq!(finished["run"]["correct_count"], 1, "{finished}");
    assert_eq!(finished["run"]["answered_count"], 1);
    assert_eq!(finished["run"]["translation_summary"]["assisted_count"], 1);
    assert_eq!(
        finished["run"]["translation_summary"]["meaning_correct_count"],
        1
    );
    assert_eq!(
        finished["run"]["translation_summary"]["independent_count"],
        0
    );
    assert_eq!(finished["question"]["translation"]["reference"], REFERENCE);
    assert_eq!(
        finished["question"]["feedback"]["submitted_answer"],
        PARAPHRASE
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let cycle = plan["current_cycle"]["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let (days,): (i16,) =
        sqlx::query_as("SELECT practice_success_days FROM learning_cycle_units WHERE cycle_id=$1")
            .bind(cycle)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(days, 0, "a prompted rewrite is not independent recall");
    sqlx::query(
        "UPDATE learning_cycle_units SET practice_next_day=(clock_timestamp() AT TIME ZONE 'Asia/Shanghai' - interval '4 hours')::date,practice_last_day=(clock_timestamp() AT TIME ZONE 'Asia/Shanghai' - interval '28 hours')::date WHERE cycle_id=$1",
    ).bind(cycle).execute(&pool).await.unwrap();
    let review = ok(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            plan["task"]["id"].as_str().unwrap()
        ),
        learning_tasks_support::start_body(Some(run_id)),
    )
    .await;
    let review_questions = format!(
        "/api/v1/me/learning-runs/{}/questions",
        review["id"].as_str().unwrap()
    );
    let next = ok(&state, &auth, "GET", &review_questions, Value::Null).await;
    assert_eq!(
        next["items"][0]["translation"]["clues"][0]["text"],
        "把标志放在页面正中央。"
    );
    let next_route = format!(
        "{review_questions}/{}/translation",
        next["items"][0]["id"].as_str().unwrap()
    );
    let independent = ok(
        &state,
        &auth,
        "POST",
        &next_route,
        step("submit", Some("Centre the logo on the page.")),
    )
    .await;
    assert_eq!(
        independent["run"]["translation_summary"]["independent_count"],
        1
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    for (answer, meaning, expected) in [
        (NOUN, "correct", 1),
        (NEGATED, "needs_work", 0),
        (REVERSED, "needs_work", 0),
    ] {
        let (_, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
        let questions = format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        );
        let q = ok(&state, &auth, "GET", &questions, Value::Null).await;
        let route = format!(
            "{questions}/{}/translation",
            q["items"][0]["id"].as_str().unwrap()
        );
        let submitted = ok(&state, &auth, "POST", &route, step("submit", Some(answer))).await;
        let facts = &submitted["question"]["translation"];
        assert_eq!(facts["stage"], "rewrite", "{submitted}");
        assert_eq!(facts["first_assessment"]["meaning"], meaning);
        let result = ok(&state, &auth, "POST", &route, step("reveal", None)).await;
        assert_eq!(result["run"]["correct_count"], expected, "{result}");
        assert_eq!(result["run"]["translation_summary"]["independent_count"], 0);
        assert_eq!(
            result["run"]["translation_summary"]["meaning_needs_work_count"],
            1 - expected
        );
    }
    let apple = wordlists_support::next::full_entry(&pool, "apple").await;
    let mixed_list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry, apple]),
    )
    .await;
    let (mixed, run) = start_translation(&state, &auth, mixed_list["id"].clone(), "mixed_v1").await;
    assert!(
        mixed["question_types"]
            .as_array()
            .unwrap()
            .contains(&json!("spelling_zh_to_en"))
    );
    let mixed_questions = ok(
        &state,
        &auth,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    let items = mixed_questions["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .filter(|q| q.get("translation").is_some())
            .count(),
        1
    );
    assert!(
        items
            .iter()
            .any(|q| q.get("translation").is_none() && q["prompt"].is_object())
    );
    server.abort();
}

#[sqlx::test]
async fn translation_replays_failed_assessment_and_ignores_a_late_review_after_reveal(
    pool: PgPool,
) {
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    let entry = published_entry(&pool, &state, REFERENCE).await;
    let list = ok(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let sent = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let examiner_sent = sent.clone();
    let examiner_release = release.clone();
    let examiner_calls = calls.clone();
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(move || {
            let sequence = examiner_calls.fetch_add(1, Ordering::SeqCst);
            let examiner_sent = examiner_sent.clone();
            let examiner_release = examiner_release.clone();
            async move {
                use axum::response::IntoResponse;
                if sequence == 0 {
                    return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                examiner_sent.notify_one();
                examiner_release.notified().await;
                completion("correct", "needs_work", "middle", None).into_response()
            }
        }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
    let (_, run) = start_translation(&state, &auth, list["id"].clone(), "only_v1").await;
    let questions = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let q = ok(&state, &auth, "GET", &questions, Value::Null).await;
    let route = format!(
        "{questions}/{}/translation",
        q["items"][0]["id"].as_str().unwrap()
    );
    let first = ok(
        &state,
        &auth,
        "POST",
        &route,
        step("submit", Some(PARAPHRASE)),
    )
    .await;
    assert_eq!(first["question"]["translation"]["stage"], "review");
    assert_eq!(first["question"]["translation"]["can_retry"], true);
    let running_state = state.clone();
    let running_auth = AuthUser {
        subject: auth.subject,
        role: auth.role.clone(),
        security_version: auth.security_version,
    };
    let retry_path = route.clone();
    let retry = tokio::spawn(async move {
        ok(
            &running_state,
            &running_auth,
            "POST",
            &retry_path,
            step("retry", None),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), sent.notified())
        .await
        .unwrap();
    let during = ok(&state, &auth, "GET", &questions, Value::Null).await;
    assert_eq!(during["items"][0]["translation"]["stage"], "checking");
    assert_eq!(
        during["items"][0]["translation"]["first_answer"],
        PARAPHRASE
    );
    let finish = ok(&state, &auth, "POST", &route, step("reveal", None)).await;
    release.notify_one();
    let late = retry.await.unwrap();
    assert_eq!(late["question"], finish["question"]);
    assert_eq!(late["run"]["answered_count"], 1);
    assert_eq!(late["run"]["correct_count"], 0);
    assert_eq!(late["run"]["translation_summary"]["uncertain_count"], 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}
