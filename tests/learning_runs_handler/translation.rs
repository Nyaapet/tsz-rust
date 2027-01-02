use crate::{account_deletion_support, learning_tasks_support, wordlists_support};
use axum::{Json, Router, body::Body, http::Request, routing::post};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{Notify, Semaphore};
use tower::ServiceExt;
use tsz_rust::{auth::extract::AuthUser, state::AppState};
use uuid::Uuid;

const CAPS: &str = "practice-config-v1,mastery-v1,translation-v1,choice-v1,strict-choice-v1,wordlist-spelling-v1,choice-en-to-zh-v1,multi-select-v1,mixed-follow-along-v1,adaptive-wordlist-v1,skill-practice-v1,skill-text-v1,practice-display-v1,wordlist-meanings-v1,unified-spelling-v1";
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
async fn continue_phase(state: &AppState, auth: &AuthUser, run: &Value) -> Value {
    let phase = run["phases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|phase| phase["state"] == "awaiting_summary")
        .unwrap();
    ok(
        state,
        auth,
        "POST",
        &format!(
            "/api/v1/me/learning-runs/{}/phases/{}/continue",
            run["id"].as_str().unwrap(),
            phase["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await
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
    publish_examples(
        pool,
        state,
        gloss,
        &[
            (first_reference, PROMPT),
            ("Centre the logo on the page.", "把标志放在页面正中央。"),
        ],
    )
    .await
}

pub(crate) async fn skill_translation_entry(pool: &PgPool, state: &AppState) -> Uuid {
    publish_examples(
        pool,
        state,
        "将某物置于中央",
        &[
            (REFERENCE, PROMPT),
            ("Centre the logo on the page.", "把标志放在页面正中央。"),
            (
                "Centre the title above the text.",
                "将标题放在正文上方正中央。",
            ),
            ("Centre the table in the room.", "把桌子放在房间正中间。"),
        ],
    )
    .await
}

async fn publish_examples(
    pool: &PgPool,
    state: &AppState,
    gloss: &str,
    examples: &[(&str, &str)],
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
    let ids: Vec<_> = examples.iter().map(|_| Uuid::now_v7()).collect();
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
    let changes: Vec<_> = examples.iter().copied().zip(ids)
        .map(|((english, chinese), sentence_id)| {
            let mut change = json!({
            "id":sentence_id,"target_locale":"en-GB","medium_locale":"zh-Hans",
            "variant":{
                "id":Uuid::now_v7(),"locale":"en-GB","level":"A1",
                "content":{"version":2,"text":english,"annotations":[]},
                "translations":[
                    {"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency","content":{"version":2,"text":chinese,"annotations":[]}},
                    {"id":Uuid::now_v7(),"locale":"zh-Hans","style":"word_for_word","content":{"version":2,"text":"把画放在墙面正中央（centre）。","annotations":[]}}
                ]
            }
            });
            if english == "Centre the logo on the page." {
                let translations = change["variant"]["translations"].as_array_mut().unwrap();
                translations[1]["content"]["text"] = json!("居中放置页面上的标志。");
                translations.push(json!({"id":Uuid::now_v7(),"locale":"zh-Hans","style":"adapted_creation","content":{"version":2,"text":"让标志在页面上居中。","annotations":[]}}));
            }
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
async fn class_translation_retries_review_and_reveals_without_double_counting(pool: PgPool) {
    use wordlists_support::classroom::{assignment, request};
    let (state, auth, list) = direct_translation_list(&pool).await;
    let (url, server) = examiner(Router::new().route(
        "/review",
        axum::routing::post(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
    let (task, work) = assignment(&state, &auth, &list, &["translation"]).await;
    let (status, turn) = request(&state, &auth, "GET", &format!("{work}/next"), Value::Null).await;
    assert_eq!(status, 200, "{turn}");
    assert_eq!(turn["question"]["question_type"], "translation");
    assert!(turn["question"]["translation"].get("reference").is_none());
    let id = turn["question"]["id"].as_str().unwrap();
    let path = format!("{work}/questions/{id}/translation");
    for input in [
        json!({"idempotency_key":Uuid::now_v7(),"action":"submit","answer":"Place the picture on the table."}),
        json!({"idempotency_key":Uuid::now_v7(),"action":"retry"}),
    ] {
        let (status, receipt) = request(&state, &auth, "POST", &path, input).await;
        assert_eq!(status, 200, "{receipt}");
        assert_eq!(receipt["question"]["stage"], "review");
        assert_eq!(receipt["work"]["progress"]["answered"], 0);
    }
    let reveal = json!({"idempotency_key":Uuid::now_v7(),"action":"reveal"});
    for _ in 0..2 {
        let (status, receipt) = request(&state, &auth, "POST", &path, reveal.clone()).await;
        assert_eq!(status, 200, "{receipt}");
        assert_eq!(receipt["question"]["stage"], "complete");
        assert!(receipt["question"]["reference"].is_string());
        assert_eq!(receipt["work"]["progress"]["answered"], 1);
        assert_eq!(receipt["work"]["progress"]["graded"], 0);
    }
    let (_, report) = request(
        &state,
        &auth,
        "GET",
        &format!("/api/v1/teacher/tasks/{task}"),
        Value::Null,
    )
    .await;
    assert_eq!(report["task"]["accuracy"], Value::Null);
    assert_eq!(report["task"]["completed"], 1);
    let (_, another_work) = assignment(&state, &auth, &list, &["translation"]).await;
    let (status, foreign) = request(
        &state,
        &auth,
        "POST",
        &format!("{another_work}/questions/{id}/translation"),
        json!({"idempotency_key":Uuid::now_v7(),"action":"reveal"}),
    )
    .await;
    assert_eq!(status, 409, "{foreign}");
    assert_eq!(foreign["code"], "revision_conflict", "{foreign}");
    server.abort();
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
async fn translation_grades_meaning_and_target_usage_independently(pool: PgPool) {
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(|Json(payload): Json<Value>| async move {
            assert_eq!(payload["model"], "translation-fixture");
            assert_eq!(payload["response_format"]["type"], "json_object");
            let input = material(&payload);
            assert_eq!(input["chinese"], PROMPT);
            assert_eq!(input["student_answer"], PARAPHRASE);
            assert!(input.get("english_reference").is_none());
            completion("correct", "needs_work", "in the middle of the wall", None)
        }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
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
    let hints = &next["items"][0]["translation"]["clues"];
    assert_eq!(
        hints,
        &json!([{"style":"word_for_word", "text":"居中放置页面上的标志。"}])
    );
    assert!(!next.to_string().contains("Centre the logo"));
    let reopened = ok(&state, &auth, "GET", &review_questions, Value::Null).await;
    assert_eq!(&reopened["items"][0]["translation"]["clues"], hints);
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

#[sqlx::test]
async fn adaptive_wordlist_translation_needs_distinct_examples_without_leaking_the_reference(
    pool: PgPool,
) {
    let (state, auth, list) = direct_translation_list(&pool).await;
    let plan=create_direct_plan(&state,&auth,json!({"task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null,
    "practice_mode":"adaptive_v1","translation_mode":"only_v1"}),true).await;
    let run = ok(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            plan["task"]["id"].as_str().unwrap()
        ),
        learning_tasks_support::start_body(None),
    )
    .await;
    let questions = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    for i in 0..4 {
        let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
        let q = &page["items"][i];
        let answer = if i == 0 {
            step("submit", Some(REFERENCE))
        } else {
            step("reveal", None)
        };
        let receipt = ok(
            &state,
            &auth,
            "POST",
            &format!("{questions}/{}/translation", q["id"].as_str().unwrap()),
            answer,
        )
        .await;
        if i == 0 {
            assert_eq!(receipt["question"]["feedback_pending"], true);
            assert!(
                receipt["question"]["translation"]
                    .get("reference")
                    .is_none()
            );
        }
        if receipt["run"]["state"] == "completed" {
            assert!(i >= 1);
            assert_eq!(receipt["run"]["adaptive"]["independent"], 0);
            assert_eq!(receipt["run"]["adaptive"]["remaining"], 0);
            return;
        }
    }
    panic!("translation did not finish");
}

async fn skill_run(pool: &PgPool, state: &AppState, auth: &AuthUser) -> Value {
    let entry = skill_translation_entry(pool, state).await;
    let list = ok(
        state,
        auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let plan=create_direct_plan(state,auth,json!({"task_type":"longterm","wordlist_ids":[list["id"]],"daily_question_count":null,"schedule":null,
    "practice_mode":"skill_v1","skill_config":{"entry":"wordlist","question_types":["translation"]}}),false).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let run = ok(
        state,
        auth,
        "POST",
        &path,
        learning_tasks_support::start_body(None),
    )
    .await;
    assert_eq!(run["target_count"], 3, "{run}");
    run
}

#[sqlx::test]
async fn skill_translation_exact_uncertain_and_distinct_materials(pool: PgPool) {
    let (mut state, auth, _) = learning_tasks_support::setup(&pool).await;
    state.learning_skills_enabled = true;
    let run = skill_run(&pool, &state, &auth).await;
    let base = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let questions = format!("{base}/questions");
    let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let prompts: std::collections::HashSet<_> = items
        .iter()
        .map(|q| {
            assert_eq!(q["skill_kind"], "translation");
            let view = &q["translation"];
            assert_eq!(view["clues"].as_array().unwrap().len(), 1);
            assert!(view.get("target_word").is_none() && view.get("reference").is_none());
            view["clues"][0]["text"].as_str().unwrap()
        })
        .collect();
    assert_eq!(prompts.len(), 3);
    let route = |index: usize| {
        format!(
            "{questions}/{}/translation",
            items[index]["id"].as_str().unwrap()
        )
    };
    let exact = step("submit", Some(REFERENCE));
    let first = ok(&state, &auth, "POST", &route(0), exact.clone()).await;
    assert_eq!(
        first["question"]["translation"]["stage"], "complete",
        "{first}"
    );
    assert_eq!(first["question"]["skill_kind"], "translation");
    assert_eq!(first["run"]["skill_progress"]["independent_correct"], 1);
    let replay = ok(&state, &auth, "POST", &route(0), exact).await;
    assert_eq!(replay["question"], first["question"]);
    let second = ok(
        &state,
        &auth,
        "POST",
        &route(1),
        step("submit", Some("Centre the logo on the page.")),
    )
    .await;
    assert_eq!(
        second["question"]["translation"]["clues"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        second["run"]["translation_summary"]["independent_count"],
        second["run"]["skill_progress"]["independent_correct"]
    );
    let pending = ok(
        &state,
        &auth,
        "POST",
        &route(2),
        step("submit", Some("Try a different phrasing.")),
    )
    .await;
    assert_eq!(pending["question"]["translation"]["can_retry"], true);
    let retry = ok(&state, &auth, "POST", &route(2), step("retry", None)).await;
    assert_eq!(retry["question"]["translation"]["can_retry"], false);
    let finished = ok(&state, &auth, "POST", &route(2), step("reveal", None)).await;
    let totals = &finished["run"]["skill_progress"];
    assert_eq!(totals["graded_count"], 2, "{finished}");
    assert_eq!(totals["first_correct"], 2);
    assert_eq!(totals["ungraded_count"], 1);
    assert_eq!(finished["question"]["translation"]["stage"], "complete");
    continue_phase(&state, &auth, &finished["run"]).await;
}

#[sqlx::test]
async fn skill_translation_rewrite_reopens_and_remedy_has_separate_progress(pool: PgPool) {
    let (mut state, auth, _) = learning_tasks_support::setup(&pool).await;
    state.learning_skills_enabled = true;
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(|Json(body): Json<Value>| async move {
            if material(&body)["student_answer"] == PARAPHRASE {
                completion("correct", "needs_work", "in the middle", None)
            } else {
                completion("uncertain", "uncertain", "", None)
            }
        }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
    let run = skill_run(&pool, &state, &auth).await;
    let base = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let questions = format!("{base}/questions");
    let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
    let route = |index: usize| {
        format!(
            "{questions}/{}/translation",
            page["items"][index]["id"].as_str().unwrap()
        )
    };
    let first = ok(
        &state,
        &auth,
        "POST",
        &route(0),
        step("submit", Some(PARAPHRASE)),
    )
    .await;
    assert_eq!(
        first["question"]["translation"]["stage"], "rewrite",
        "{first}"
    );
    let restored = ok(&state, &auth, "GET", &questions, Value::Null).await;
    assert_eq!(
        first["question"]["translation"],
        restored["items"][0]["translation"]
    );
    let rewrite = step("rewrite", Some(REFERENCE));
    let receipt = ok(&state, &auth, "POST", &route(0), rewrite.clone()).await;
    let replay = ok(&state, &auth, "POST", &route(0), rewrite).await;
    assert_eq!(receipt["question"], replay["question"]);
    let totals = &receipt["run"]["translation_summary"];
    assert_eq!(
        (
            totals["meaning_correct_count"].as_i64(),
            totals["independent_count"].as_i64(),
            totals["assisted_count"].as_i64()
        ),
        (Some(1), Some(0), Some(1))
    );
    let skill = &receipt["run"]["skill_progress"];
    assert_eq!(
        (
            skill["meaning_correct"].as_i64(),
            skill["independent_use"].as_i64(),
            skill["assisted_use"].as_i64()
        ),
        (Some(1), Some(0), Some(1))
    );
    assert_eq!(receipt["run"]["skill_progress"]["independent_correct"], 0);
    assert_eq!(receipt["run"]["skill_progress"]["first_correct"], 1);
    assert_eq!(receipt["run"]["answered_count"], 1);
    for i in 1..=2 {
        ok(&state, &auth, "POST", &route(i), step("reveal", None)).await;
    }
    let finished_run = ok(&state, &auth, "GET", &base, Value::Null).await;
    continue_phase(&state, &auth, &finished_run).await;
    let run_id: Uuid = serde_json::from_value(run["id"].clone()).unwrap();
    let list: Uuid = sqlx::query_scalar(
        "SELECT source_wordlist_id FROM learning_questions WHERE run_id=$1 LIMIT 1",
    )
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let progress = ok(
        &state,
        &auth,
        "GET",
        &format!("/api/v1/me/wordlists/{list}/learning-progress"),
        Value::Null,
    )
    .await;
    let result = &progress["items"][0]["units"][0]["results"][0];
    assert_eq!(result["answered"], 3, "{progress}");
    assert_eq!(result["graded"], 3);
    assert_eq!(result["correct"], 1);
    assert_eq!(result["skill_status"], "weak");
    sqlx::query(
        "UPDATE learning_answers SET accepted_at=accepted_at-interval '11 minutes' WHERE run_id=$1",
    )
    .bind(run_id)
    .execute(&pool)
    .await
    .unwrap();
    let next = format!("{base}/remedies/next");
    let issue = || json!({"idempotency_key":Uuid::now_v7()});
    let remedy = ok(&state, &auth, "POST", &next, issue()).await;
    assert_eq!(remedy["status"], "ready", "{remedy}");
    assert_eq!(remedy["question"]["translation"]["stage"], "answer");
    assert_eq!(
        remedy["question"]["translation"]["clues"][0]["text"],
        "把桌子放在房间正中间。"
    );
    assert!(
        remedy["question"]["translation"]
            .get("first_answer")
            .is_none()
    );
    let remedy_path = format!(
        "{base}/remedies/{}/translation",
        remedy["remedy_id"].as_str().unwrap()
    );
    let legacy_path = format!(
        "{base}/remedies/{}/answers",
        remedy["remedy_id"].as_str().unwrap()
    );
    assert_eq!(
        api(
            &state,
            &auth,
            "POST",
            &legacy_path,
            json!({"idempotency_key":Uuid::now_v7(),"answer":"wrong"})
        )
        .await
        .0,
        400
    );
    let input = step("submit", Some("Another possible sentence."));
    let unconfirmed = ok(&state, &auth, "POST", &remedy_path, input.clone()).await;
    let mut changed = input;
    changed["answer"] = json!("Different answer");
    assert_eq!(
        api(&state, &auth, "POST", &remedy_path, changed).await.0,
        409
    );
    assert_eq!(
        unconfirmed["question"]["translation"]["can_retry"], true,
        "{unconfirmed}"
    );
    let resumed = ok(&state, &auth, "POST", &next, issue()).await;
    assert_eq!(
        resumed["question"]["translation"],
        unconfirmed["question"]["translation"]
    );
    let reveal = step("reveal", None);
    let completed = ok(&state, &auth, "POST", &remedy_path, reveal.clone()).await;
    assert_eq!(completed["status"], "answered");
    assert!(completed["is_correct"].is_null());
    assert_eq!(completed["question"]["translation"]["stage"], "complete");
    assert_eq!(
        ok(&state, &auth, "POST", &remedy_path, reveal).await,
        completed
    );
    let after = ok(&state, &auth, "GET", &base, Value::Null).await;
    assert_eq!(after["answered_count"], 3);
    assert_eq!(after["translation_summary"]["assisted_count"], 1);
    assert_eq!(after["translation_summary"]["uncertain_count"], 0);
    server.abort();
}

#[sqlx::test]
async fn skill_translation_three_sentences_share_one_usage_skill(pool: PgPool) {
    let (mut state, auth, _) = learning_tasks_support::setup(&pool).await;
    state.learning_skills_enabled = true;
    let mut run = skill_run(&pool, &state, &auth).await;
    for day in 1..=2 {
        let questions = format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        );
        let page = ok(&state, &auth, "GET", &questions, Value::Null).await;
        assert_eq!(page["items"].as_array().unwrap().len(), 3);
        for q in page["items"].as_array().unwrap() {
            let english = match q["translation"]["clues"][0]["text"].as_str().unwrap() {
                PROMPT => REFERENCE,
                "居中放置页面上的标志。" => "Centre the logo on the page.",
                "将标题放在正文上方正中央。" => "Centre the title above the text.",
                "把桌子放在房间正中间。" => "Centre the table in the room.",
                text => panic!("unexpected prompt {text}"),
            };
            let path = format!("{questions}/{}/translation", q["id"].as_str().unwrap());
            let receipt = ok(&state, &auth, "POST", &path, step("submit", Some(english))).await;
            run = receipt["run"].clone();
        }
        let totals = &run["skill_progress"];
        assert_eq!(totals["goal_count"], 1);
        assert_eq!(totals["meaning_correct"], 3);
        assert_eq!(totals["independent_use"], 1);
        assert_eq!(totals["mastered_skills"], day - 1);
        let state_rows:Vec<(i16,i32)>=sqlx::query_as("SELECT DISTINCT practice_success_days,practice_next_day-practice_last_day FROM learning_cycle_units").fetch_all(&pool).await.unwrap();
        assert_eq!(state_rows, vec![(day as i16, if day == 1 { 1 } else { 3 })]);
        run = continue_phase(&state, &auth, &run).await;
        if day == 1 {
            sqlx::query("UPDATE learning_cycle_units SET practice_last_day=practice_last_day-1,practice_last_success_day=practice_last_success_day-1,practice_next_day=practice_next_day-1").execute(&pool).await.unwrap();
            let url = format!(
                "/api/v1/me/learning-plans/{}/runs",
                run["task_id"].as_str().unwrap()
            );
            run = ok(
                &state,
                &auth,
                "POST",
                &url,
                learning_tasks_support::start_body(None),
            )
            .await;
        }
    }
}

#[sqlx::test]
async fn class_v2_translation_remedy_retains_separate_receipt(pool: PgPool) {
    use wordlists_support::classroom::{assignment_v2, versioned};
    let (state, auth, list) = direct_translation_list(&pool).await;
    let (_, work) = assignment_v2(
        &state,
        &auth,
        &[list],
        &["translation"],
        json!({"translation":1}),
    )
    .await;
    let (status, turn) = versioned(
        &state,
        &auth,
        "GET",
        &format!("{work}/next"),
        Value::Null,
        "v2",
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    let id = turn["question"]["id"].as_str().unwrap();
    let main = format!("{work}/questions/{id}/translation");
    let reveal = json!({"idempotency_key":Uuid::now_v7(),"action":"reveal"});
    let (status, first) = versioned(&state, &auth, "POST", &main, reveal, "v2").await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["work"]["progress"]["graded"], 1);
    assert_eq!(first["work"]["progress"]["correct"], 0);
    sqlx::query("UPDATE class_answers SET accepted_at=accepted_at-interval '12 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, turn) = versioned(
        &state,
        &auth,
        "POST",
        &format!("{work}/remedies/next"),
        json!({"idempotency_key":Uuid::now_v7()}),
        "v2",
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    let rid = turn["remedy_id"].as_str().unwrap();
    let path = format!("{work}/remedies/{rid}/translation");
    assert_ne!(
        turn["question"]["translation"]["clues"],
        first["question"]["clues"]
    );
    let exact = if first["question"]["reference"] == REFERENCE {
        "Centre the logo on the page."
    } else {
        REFERENCE
    };
    let submit = json!({"idempotency_key":Uuid::now_v7(),"action":"submit","answer":exact});
    for _ in 0..2 {
        let (status, reply) = versioned(&state, &auth, "POST", &path, submit.clone(), "v2").await;
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["question"]["stage"], "complete");
        assert_eq!(reply["work"]["progress"], first["work"]["progress"]);
    }
    let correct: bool = sqlx::query_scalar("SELECT correct FROM class_remedies WHERE id=$1::uuid")
        .bind(rid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(correct);
    assert_eq!(
        versioned(
            &state,
            &auth,
            "GET",
            &format!("{work}/questions/{rid}/translation"),
            Value::Null,
            "v2"
        )
        .await
        .0,
        409
    );
}

#[sqlx::test]
async fn class_v2_translation_review_settles_the_original_submission_after_early_end(pool: PgPool) {
    settlement_race(&pool, Boundary::TeacherEnds).await;
}

#[sqlx::test]
async fn class_v2_translation_review_crosses_deadline(pool: PgPool) {
    settlement_race(&pool, Boundary::Deadline).await;
}

#[sqlx::test]
async fn class_v2_translation_review_crosses_a_learning_day(pool: PgPool) {
    settlement_race(&pool, Boundary::NextDay).await;
}

#[sqlx::test]
async fn class_v2_translation_review_rechecks_sources_at_rollover(pool: PgPool) {
    settlement_race(&pool, Boundary::Revoke).await;
}

#[sqlx::test]
async fn class_v2_translation_rewrite_preserves_first_grade_at_rollover(pool: PgPool) {
    settlement_race(&pool, Boundary::Rewrite).await;
}

#[sqlx::test]
async fn class_v2_translation_teacher_can_end_while_rewrite_is_pending(pool: PgPool) {
    settlement_race(&pool, Boundary::EndAfterReview).await;
}

#[derive(Clone, Copy, PartialEq)]
enum Boundary {
    TeacherEnds,
    Deadline,
    NextDay,
    Revoke,
    Rewrite,
    EndAfterReview,
}

async fn settlement_race(pool: &PgPool, boundary: Boundary) {
    use wordlists_support::classroom::{assignment_v2, versioned};
    let pool = crate::learning_plans::controlled_clock(pool).await;
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-17T19:59:59Z'")
        .execute(&pool)
        .await
        .unwrap();
    let (state, auth, list) = direct_translation_list(&pool).await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let acknowledged = entered.clone();
    let resume = release.clone();
    let (url, server) = examiner(Router::new().route(
        "/review",
        post(move || {
            let accepted = acknowledged.clone();
            let resume = resume.clone();
            async move {
                accepted.notify_one();
                resume.notified().await;
                completion("correct", "needs_work", "middle", None)
            }
        }),
    ))
    .await;
    let state = state.with_translation_reviewer_for_test(&url);
    let (task, work) = assignment_v2(&state, &auth, &[list], &["translation"], json!({})).await;
    if !matches!(boundary, Boundary::TeacherEnds | Boundary::EndAfterReview) {
        sqlx::query("UPDATE class_tasks SET kind='daily',daily_count=1,start_date='2026-10-17',end_date='2026-10-17'::date+$2::int WHERE id=$1::uuid")
            .bind(&task).bind(i32::from(matches!(boundary,Boundary::NextDay|Boundary::Rewrite))).execute(&pool).await.unwrap();
    }
    // A second student finishes before the class is closed, then leaves
    // while the first student's translation is still awaiting a decision.
    let departed = if matches!(boundary, Boundary::TeacherEnds | Boundary::Deadline) {
        let (_, peer) = crate::account_deletion_support::setup_bound(&pool).await;
        let member = Uuid::now_v7();
        let peer_work = Uuid::now_v7();
        let class: Uuid =
            sqlx::query_scalar("SELECT class_id FROM class_targets WHERE task_id=$1::uuid")
                .bind(&task)
                .fetch_one(&pool)
                .await
                .unwrap();
        sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES($1,$2,$3,'approved',clock_timestamp())")
            .bind(member).bind(class).bind(peer.subject).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO class_works(id,task_id,student_id,profile,completed_day) SELECT $1,task_id,$2,profile,'2026-10-17' FROM class_works WHERE task_id=$3::uuid")
            .bind(peer_work).bind(peer.subject).bind(&task).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO class_recipients(task_id,class_id,student_id,work_id,member_id) VALUES($1::uuid,$2,$3,$4,$5)")
            .bind(&task).bind(class).bind(peer.subject).bind(peer_work).bind(member).execute(&pool).await.unwrap();
        sqlx::query("UPDATE class_tasks SET assigned_count=2 WHERE id=$1::uuid")
            .bind(&task)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type)
            SELECT gen_random_uuid(),$1,id,unit_key,gen_random_uuid(),'peer','2026-10-17',true,'translation' FROM class_goals WHERE task_id=$2::uuid")
            .bind(peer_work).bind(&task).execute(&pool).await.unwrap();
        Some((class, member))
    } else {
        None
    };
    let (_, turn) = versioned(
        &state,
        &auth,
        "GET",
        &format!("{work}/next"),
        Value::Null,
        "v2",
    )
    .await;
    let route = format!(
        "{work}/questions/{}/translation",
        turn["question"]["id"].as_str().unwrap()
    );
    let reviewing = versioned(
        &state,
        &auth,
        "POST",
        &route,
        step("submit", Some(PARAPHRASE)),
        "v2",
    );
    let end_task = || async {
        let path = format!("/api/v1/teacher/tasks/{task}");
        let (_, detail) = versioned(&state, &auth, "GET", &path, Value::Null, "v2").await;
        let input = json!({"idempotency_key":Uuid::now_v7(),"expected_revision":detail["task"]["report"]["revision"]});
        let (status, ended) =
            versioned(&state, &auth, "POST", &format!("{path}/end"), input, "v2").await;
        assert_eq!(status, 200, "{ended}");
    };
    let closing = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        match boundary {
            Boundary::TeacherEnds => end_task().await,
            Boundary::Rewrite | Boundary::EndAfterReview => {}
            _ => {
                sqlx::query("UPDATE plan_clock.instant SET at='2026-10-17T20:00:01Z'")
                    .execute(&pool)
                    .await
                    .unwrap();
                if boundary == Boundary::Revoke {
                    sqlx::query("UPDATE class_sources SET grant_generation=grant_generation+1 WHERE task_id=$1::uuid").bind(&task).execute(&pool).await.unwrap();
                }
            }
        }
        if let Some((class, member)) = departed {
            let (status, removed) = versioned(
                &state,
                &auth,
                "DELETE",
                &format!("/api/v1/teacher/classes/{class}/members/{member}"),
                Value::Null,
                "v2",
            )
            .await;
            assert_eq!(status, 204, "{removed}");
        }
        release.notify_one();
    };
    let ((status, reply), _) = tokio::join!(reviewing, closing);
    server.abort();
    if boundary == Boundary::Revoke {
        assert_eq!(status, 409);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM class_answers")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        return;
    }
    if boundary == Boundary::EndAfterReview {
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["question"]["stage"], "rewrite");
        end_task().await;
        let (_, ended) = versioned(
            &state,
            &auth,
            "GET",
            &format!("{work}/next"),
            Value::Null,
            "v2",
        )
        .await;
        assert_eq!(ended["work"]["blocked"], false, "{ended}");
        assert_eq!(ended["work"]["status"], "completed", "{ended}");
        assert_eq!(
            versioned(&state, &auth, "GET", &route, Value::Null, "v2")
                .await
                .0,
            409
        );
    }
    if boundary == Boundary::Rewrite {
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["question"]["stage"], "rewrite");
        assert_eq!(reply["work"]["progress"]["answered"], 1, "{reply}");
        sqlx::query("UPDATE plan_clock.instant SET at='2026-10-17T20:00:01Z'")
            .execute(&pool)
            .await
            .unwrap();
        let (_, turn) = versioned(
            &state,
            &auth,
            "GET",
            &format!("{work}/next"),
            Value::Null,
            "v2",
        )
        .await;
        assert!(turn["question"].is_null(), "{turn}");
        assert_eq!(turn["work"]["progress"]["correct"], 0, "{turn}");
        let (status, second) = versioned(
            &state,
            &auth,
            "POST",
            &route,
            step("rewrite", Some(REFERENCE)),
            "v2",
        )
        .await;
        assert_eq!(status, 200, "{second}");
        assert_eq!(second["question"]["stage"], "complete");
        assert_eq!(second["work"]["progress"]["correct"], 0);
    }
    if matches!(boundary, Boundary::TeacherEnds | Boundary::Deadline) {
        assert_eq!(status, 409, "{reply}");
        assert_eq!(
            versioned(&state, &auth, "GET", &route, Value::Null, "v2")
                .await
                .0,
            409
        );
    }
    if let Some((class, _)) = departed {
        for suffix in [String::new(), format!("?class_id={class}")] {
            let (status, detail) = versioned(
                &state,
                &auth,
                "GET",
                &format!("/api/v1/teacher/tasks/{task}{suffix}"),
                Value::Null,
                "v2",
            )
            .await;
            assert_eq!(status, 200, "{detail}");
            assert_eq!(detail["members"].as_array().unwrap().len(), 1);
            let frozen = &detail["task"];
            assert_eq!(frozen["participating"], 2, "{suffix} {frozen}");
            assert_eq!(frozen["completed"], 2, "{suffix} {frozen}");
            assert_eq!(frozen["report"]["active"], 1);
            assert_eq!(frozen["accuracy"], 50.0);
            assert_eq!(frozen["report"]["by_type"][0]["answered"], 2);
            assert_eq!(frozen["report"]["by_type"][0]["correct"], 1);
        }
    }
    let facts: Vec<(String, bool, bool)> =
        sqlx::query_as("SELECT business_day::text,graded,correct FROM class_answers WHERE work_id IN (SELECT id FROM class_works WHERE student_id=$1)")
            .bind(auth.subject).fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        facts,
        vec![("2026-10-17".to_string(), true, false)],
        "{reply}"
    );

    let (status, detail) = versioned(
        &state,
        &auth,
        "GET",
        &format!("/api/v1/teacher/tasks/{task}"),
        Value::Null,
        "v2",
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(
        detail["task"]["report"]["by_type"][0]["answered"],
        if departed.is_some() { 2 } else { 1 },
        "{detail}"
    );
    assert_eq!(
        detail["task"]["report"]["by_type"][0]["correct"],
        if departed.is_some() { 1 } else { 0 },
        "{detail}"
    );
}
