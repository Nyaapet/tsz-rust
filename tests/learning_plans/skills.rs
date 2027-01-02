use super::*;
use crate::{account_deletion_support, wordlists_support};
use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use tower::ServiceExt;
const LEGACY: &str = "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,handwriting-v1,choice-en-to-zh-v1,unified-spelling-v1,mixed-follow-along-v1,multi-select-v1,translation-v1,wordlist-meanings-v1,adaptive-wordlist-v1,practice-display-v1";
const PLANS: &str = "/api/v1/me/learning-plans";
async fn send(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    url: &str,
    body: Value,
    modern: bool,
) -> (u16, Value) {
    let caps = if modern {
        format!("{LEGACY},skill-practice-v1,skill-text-v1")
    } else {
        LEGACY.into()
    };
    send_caps(state, auth, method, url, body, &caps).await
}
async fn send_caps(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    url: &str,
    body: Value,
    caps: &str,
) -> (u16, Value) {
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", auth.security_version)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header("X-TSZ-Learning-Capabilities", caps)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}
async fn api(state: &AppState, auth: &AuthUser, method: &str, path: &str, body: Value) -> Value {
    let (status, v) = send(state, auth, method, path, body, true).await;
    assert_eq!(status, 200, "{method} {path}: {v}");
    v
}
async fn continue_phase(state: &AppState, auth: &AuthUser, run: &Value) -> Value {
    let phase = run["phases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|phase| phase["state"] == "awaiting_summary")
        .unwrap();
    api(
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
#[sqlx::test]
async fn skill_legacy_modes_unchanged(pool: PgPool) {
    let (s, a, _) = fixture(&pool, 1).await;
    let path = "/api/v1/me/learning-capabilities";
    let (_, old) = send(&s, &a, "GET", path, Value::Null, false).await;
    assert_eq!(old["practice_modes"], json!(["mastery_v1", "adaptive_v1"]));
}
#[sqlx::test]
async fn skill_preview_matches_started_batch(pool: PgPool) {
    let (s, a, list) = fixture(&pool, 4).await;
    let mut s = s;
    s.learning_skills_enabled = true;
    let mut body = preview_body(list, Some(20));
    body["practice_mode"] = json!("skill_v1");
    body["skill_config"] = json!({"entry":"plan","question_types":["spelling"]});
    let preview = api(&s, &a, "POST", &format!("{PLANS}/preview"), body.clone()).await;
    assert_eq!(preview["skill_preview"]["main_count"], 4, "{preview}");
    assert_eq!(preview["skill_preview"]["goal_count"], 4);
    body["name"] = json!("考点测试");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = api(&s, &a, "POST", PLANS, body).await;
    let id = plan["task"]["id"].as_str().unwrap();
    let day = api(
        &s,
        &a,
        "GET",
        &format!(
            "/api/v1/me/check-ins/{}",
            preview["business_day"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(day["day"]["total"], 2, "before starting");
    let run = api(
        &s,
        &a,
        "POST",
        &format!("{PLANS}/{id}/runs"),
        start_body(None),
    )
    .await;
    assert_eq!(run["target_count"], 4);
    let phases: Vec<(i16, String, String, i32)> = sqlx::query_as(
        "SELECT phase_index,kind,state,question_count FROM learning_run_phases WHERE run_id=$1 ORDER BY phase_index",
    )
    .bind(Uuid::parse_str(run["id"].as_str().unwrap()).unwrap())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(phases, vec![(0, "dictation".into(), "active".into(), 4)]);
    let path = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    assert_eq!(send(&s, &a, "GET", &path, Value::Null, false).await.0, 409);
    let page = api(&s, &a, "GET", &format!("{path}/questions"), Value::Null).await;
    let mut last_receipt = Value::Null;
    let mut last_answer = Value::Null;
    for (i, q) in page["items"].as_array().unwrap().iter().enumerate() {
        let answer = answer_body(q, if i == 0 { "wrong" } else { "apple" });
        let receipt = api(&s, &a, "POST", &answer_path(&run), answer.clone()).await;
        let answer_for_replay = answer.clone();
        let again = api(&s, &a, "POST", &answer_path(&run), answer).await;
        assert_eq!(receipt["answer_id"], again["answer_id"]);
        last_receipt = receipt;
        last_answer = answer_for_replay;
    }
    assert_eq!(last_receipt["phase_completed"], true);
    assert_eq!(last_receipt["run"]["phase_state"], "awaiting_summary");
    let phase_id = last_receipt["run"]["phases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|phase| phase["state"] == "awaiting_summary")
        .and_then(|phase| phase["id"].as_str())
        .unwrap();
    let summary_page = api(&s, &a, "GET", &format!("{path}/questions"), Value::Null).await;
    assert!(summary_page["items"].as_array().unwrap().is_empty());
    let completed = api(
        &s,
        &a,
        "POST",
        &format!("{path}/phases/{phase_id}/continue"),
        Value::Null,
    )
    .await;
    assert_eq!(completed["state"], "completed");
    let replay = api(&s, &a, "POST", &answer_path(&run), last_answer).await;
    assert_eq!(replay["phase_completed"], true);
    assert_eq!(replay["phase_summary"], last_receipt["phase_summary"]);
    assert_eq!(
        api(
            &s,
            &a,
            "POST",
            &format!("{path}/phases/{phase_id}/continue"),
            Value::Null,
        )
        .await["id"],
        completed["id"]
    );
    let done = api(&s, &a, "GET", &path, Value::Null).await;
    assert_eq!(done["state"], "completed");
    assert_eq!(done["skill_progress"]["main_total"], 4);
    assert_eq!(done["skill_progress"]["first_correct"], 3);
    // Both clues point to apple. Its spelling was already shown after the error.
    assert_eq!(done["skill_progress"]["independent_correct"], 0);
    assert_eq!(done["skill_progress"]["remedy_count"], 2);
}

#[sqlx::test]
async fn spelling_skill_run_starts_with_dictation_phase(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 4).await;
    let mut state = state;
    state.learning_skills_enabled = true;
    let mut body = preview_body(list, Some(20));
    body["practice_mode"] = json!("skill_v1");
    body["skill_config"] = json!({
        "entry": "plan",
        "question_types": ["spelling"]
    });
    let preview = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/preview"),
        body.clone(),
    )
    .await;
    assert_eq!(preview["skill_preview"]["groups"][0]["kind"], "dictation");
    body["name"] = json!("单选听写阶段启动");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = api(&state, &auth, "POST", PLANS, body).await;
    let run = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        start_body(None),
    )
    .await;
    assert_eq!(run["phase_state"], "active");
    assert_eq!(run["phases"][0]["kind"], "dictation");
}

#[sqlx::test]
async fn mixed_choice_and_spelling_skill_run_starts(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let mut state = state;
    state.learning_skills_enabled = true;
    for (i, (word, definition)) in [("riverbank", "河岸"), ("moon", "月亮"), ("torch", "火把")]
        .iter()
        .enumerate()
    {
        sqlx::query(
            "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position)
             VALUES($1,gen_random_uuid(),$2,$3)",
        )
        .bind(list)
        .bind(json!({"word":word,"definition":definition}))
        .bind(1 + i as i32)
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut body = preview_body(list, None);
    body["practice_mode"] = json!("skill_v1");
    body["skill_config"] = json!({
        "entry": "wordlist",
        "question_types": ["single_choice", "spelling"]
    });
    let preview = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/preview"),
        body.clone(),
    )
    .await;
    body["name"] = json!("混合选择听写启动");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = api(&state, &auth, "POST", PLANS, body).await;
    let run = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        start_body(None),
    )
    .await;
    assert_eq!(run["phase_state"], "active", "{run}");
    assert_eq!(run["phases"][0]["kind"], "single_choice", "{run}");
    assert_eq!(run["phases"][1]["kind"], "dictation", "{run}");
}

#[sqlx::test]
async fn mixed_many_choice_and_spelling_skill_run_starts(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 29).await;
    let mut state = state;
    state.learning_skills_enabled = true;
    for i in 0..9 {
        sqlx::query(
            "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position)
             VALUES($1,gen_random_uuid(),$2,$3)",
        )
        .bind(list)
        .bind(json!({"word":format!("custom{i}"),"definition":format!("自定义{i}")}))
        .bind(29 + i)
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut body = preview_body(list, None);
    body["practice_mode"] = json!("skill_v1");
    body["skill_config"] = json!({
        "entry": "wordlist",
        "question_types": ["single_choice", "spelling"]
    });
    let preview = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/preview"),
        body.clone(),
    )
    .await;
    body["name"] = json!("大量混合选择听写启动");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = api(&state, &auth, "POST", PLANS, body).await;
    let run = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        start_body(None),
    )
    .await;
    assert_eq!(run["phase_state"], "active", "{run}");
    assert_eq!(run["phases"][0]["kind"], "single_choice", "{run}");
    assert_eq!(run["phases"][1]["kind"], "dictation", "{run}");
}

#[sqlx::test]
async fn skill_remedy_does_not_change_first_answer(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let (mut s, a, list) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    let mut b = preview_body(list, None);
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"wordlist","question_types":["spelling"]});
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), b.clone()).await;
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    b["name"] = json!("词表测试");
    b["idempotency_key"] = json!(Uuid::now_v7());
    let created = api(&s, &a, "POST", PLANS, b).await;
    let plan = created["task"]["id"].as_str().unwrap();
    let run = api(
        &s,
        &a,
        "POST",
        &format!("{PLANS}/{plan}/runs"),
        start_body(None),
    )
    .await;
    let url = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let page = api(&s, &a, "GET", &format!("{url}/questions"), Value::Null).await;
    let q = &page["items"][0];
    let receipt = api(&s, &a, "POST", &answer_path(&run), answer_body(q, "wrong")).await;
    continue_phase(&s, &a, &receipt["run"]).await;
    let mut before = preview_body(list, None);
    before["practice_mode"] = json!("skill_v1");
    before["skill_config"] = json!({"entry":"wordlist","question_types":["spelling"]});
    let reopen = api(&s, &a, "POST", &format!("{PLANS}/preview"), before).await;
    assert_eq!(reopen["previous_practice"]["run_id"], run["id"]);
    let next = format!("{url}/remedies/next");
    let request = json!({"idempotency_key":Uuid::now_v7()});
    let wait = api(&s, &a, "POST", &next, request.clone()).await;
    assert_eq!(wait["status"], "cooldown");
    sqlx::query("UPDATE plan_clock.instant SET at=at+interval '10 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let again = api(&s, &a, "POST", &next, request.clone()).await;
    assert_eq!(again["status"], "ready");
    assert_eq!(again, api(&s, &a, "POST", &next, request).await);
    let submit = format!(
        "{url}/remedies/{}/answers",
        again["remedy_id"].as_str().unwrap()
    );
    let body = json!({"idempotency_key":Uuid::now_v7(),"answer":"apple"});
    let result = api(&s, &a, "POST", &submit, body.clone()).await;
    assert_eq!(result["is_correct"], true);
    assert_eq!(result, api(&s, &a, "POST", &submit, body).await);
    let done = api(&s, &a, "GET", &url, Value::Null).await;
    assert_eq!(done["skill_progress"]["corrected_count"], 1);
    assert_eq!(done["skill_progress"]["remedy_remaining"], 0);
    assert_eq!(done["correct_count"], 0);
    assert_eq!(done["target_count"], 1);
}

#[sqlx::test]
async fn skill_daily_cross_day_after_wrong_and_concurrent_replay(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let (mut s, a, list) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    let mut input = preview_body(list, Some(10));
    input["practice_mode"] = json!("skill_v1");
    input["skill_config"] = json!({"entry":"plan","question_types":["spelling"]});
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), input.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 1);
    input["name"] = json!("跨日复习");
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let plan = api(&s, &a, "POST", PLANS, input).await;
    let path = format!("{PLANS}/{}", plan["task"]["id"].as_str().unwrap());
    for (day, days, spacing) in [(0, 0, 1), (1, 1, 1), (2, 2, 3)] {
        if day > 0 {
            sqlx::query("UPDATE plan_clock.instant SET at=at+interval '1 day'")
                .execute(&pool)
                .await
                .unwrap();
        }
        let current = api(&s, &a, "GET", &path, Value::Null).await;
        assert_eq!(current["can_start"], true, "{current}");
        let run = api(&s, &a, "POST", &format!("{path}/runs"), start_body(None)).await;
        let qs = api(
            &s,
            &a,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        let request = answer_body(&qs["items"][0], if day == 0 { "bad" } else { "apple" });
        let url = answer_path(&run);
        let (first, replay) = tokio::join!(
            api(&s, &a, "POST", &url, request.clone()),
            api(&s, &a, "POST", &url, request)
        );
        assert_eq!(first["answer_id"], replay["answer_id"]);
        continue_phase(&s, &a, &first["run"]).await;
        let state:(i16,i32)=sqlx::query_as("SELECT practice_success_days,practice_next_day-practice_last_day FROM learning_cycle_units").fetch_one(&pool).await.unwrap();
        assert_eq!(state, (days, spacing));
        assert_eq!(first["run"]["target_count"], 1);
        let done = api(&s, &a, "GET", &path, Value::Null).await;
        assert_eq!(done["can_start"], false);
    }
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM learning_completions),(SELECT count(*) FROM learning_skill_evidence),(SELECT count(*) FROM learning_answers)").fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (3, 3, 3));
}

#[sqlx::test]
#[ignore = "isolated preview and first-batch timing"]
async fn skill_supply_baseline(pool: PgPool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing_subscriber::prelude::*;
    static SQL: AtomicUsize = AtomicUsize::new(0);
    struct Counter;
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Counter {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "sqlx::query" {
                SQL.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    // Only count SQL events for this isolated run. No statement or parameter logging.
    let subscriber = tracing_subscriber::registry().with(Counter);
    let _guard = tracing::subscriber::set_default(subscriber);
    let read = || SQL.swap(0, Ordering::Relaxed);

    use std::time::Instant;
    let (mut state, auth) = crate::account_deletion_support::setup_bound(&pool).await;
    state.learning_skills_enabled = true;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'B1','AmE')",
    )
    .bind(auth.subject)
    .execute(&pool)
    .await
    .unwrap();
    for n in [20, 200, 1000] {
        let custom:Vec<_>=(0..n).map(|i|json!({"item_id":Uuid::now_v7(),"custom_word":{"word":format!("sample{}{}{}",(b'a'+(i/676)as u8)as char,(b'a'+((i/26)%26)as u8)as char,(b'a'+(i%26)as u8)as char),"definition":format!("样本{i:04}")},"private_note":""})).collect();
        let added = api(
            &state,
            &auth,
            "POST",
            "/api/v1/me/wordlists",
            json!({"idempotency_key":Uuid::now_v7(),"name":"基线","items":custom}),
        )
        .await;
        let list: Uuid = serde_json::from_value(added["id"].clone()).unwrap();
        for mode in ["mastery_v1", "adaptive_v1", "skill_v1"] {
            let mut body = preview_body(list, None);
            body["practice_mode"] = json!(mode);
            if mode == "skill_v1" {
                body["skill_config"] = json!({"entry":"wordlist","question_types":["spelling"]});
            } else {
                body["question_type"] = json!("form_spelling_zh_to_en");
            }
            read();
            let time = Instant::now();
            let p = api(
                &state,
                &auth,
                "POST",
                &format!("{PLANS}/preview"),
                body.clone(),
            )
            .await;
            let cold = time.elapsed().as_millis();
            let qc = read();
            let time = Instant::now();
            let hot = api(
                &state,
                &auth,
                "POST",
                &format!("{PLANS}/preview"),
                body.clone(),
            )
            .await;
            let warm = time.elapsed().as_millis();
            let qw = read();
            assert_eq!(p["eligible_count"], hot["eligible_count"]);
            body["preview_fingerprint"] = p["preview_fingerprint"].clone();
            body["name"] = json!("基线");
            body["idempotency_key"] = json!(Uuid::now_v7());
            if mode == "adaptive_v1" {
                body["reuse_active"] = json!(true);
            }
            let plan = api(&state, &auth, "POST", PLANS, body).await;
            read();
            let time = Instant::now();
            let run = api(
                &state,
                &auth,
                "POST",
                &format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap()),
                start_body(None),
            )
            .await;
            let _page = api(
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
            println!(
                "sample n={n} {mode} cold={cold} warm={warm} start={} main={} sql={qc}/{qw}/{}",
                time.elapsed().as_millis(),
                run["target_count"],
                read()
            );
        }
        read();
        let time = Instant::now();
        let (_, url) = crate::wordlists_support::classroom::assignment(
            &state,
            &auth,
            &json!(list),
            &["spelling"],
        )
        .await;
        let elapsed = time.elapsed().as_millis();
        let setup_queries = read();
        let t = Instant::now();
        let (status, _) = crate::wordlists_support::classroom::request(
            &state,
            &auth,
            "GET",
            &format!("{url}/next"),
            Value::Null,
        )
        .await;
        assert_eq!(status, 200);
        println!(
            "class n={n} setup_preview_publish={elapsed} next={} sql={setup_queries}/{}",
            t.elapsed().as_millis(),
            read()
        );
    }
}

#[sqlx::test]
async fn skill_twenty_plus_four_preserves_budget_rewards_and_check_in(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    sqlx::query("UPDATE plan_clock.instant SET at=statement_timestamp()-interval '1 day'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../ops/enable-learning-rewards.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE plan_clock.instant SET at=statement_timestamp()")
        .execute(&pool)
        .await
        .unwrap();
    let (mut s, a, list) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    let words = [
        "bear", "book", "cake", "door", "egg", "fish", "gold", "hair", "ice", "jelly", "key",
        "land", "moon", "nest", "oak", "pear", "queen", "rose", "star",
    ];
    for (i, word) in words.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)")
        .bind(list).bind(json!({"word":word,"definition":format!("样本{i:02}")})).bind((i+1)as i32).execute(&pool).await.unwrap();
    }
    let mut input = preview_body(list, Some(20));
    input["practice_mode"] = json!("skill_v1");
    input["skill_config"] = json!({"entry":"plan","question_types":["spelling"]});
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), input.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 20);
    input["name"] = json!("首答与补练");
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let plan = api(&s, &a, "POST", PLANS, input).await;
    let task = plan["task"]["id"].as_str().unwrap();
    let run = api(
        &s,
        &a,
        "POST",
        &format!("{PLANS}/{task}/runs"),
        start_body(None),
    )
    .await;
    let path = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let page = api(
        &s,
        &a,
        "GET",
        &format!("{path}/questions?page_size=50"),
        Value::Null,
    )
    .await;
    let key = |q: &Value| -> &'static str {
        q["prompt"]["definition"]
            .as_str()
            .unwrap()
            .strip_prefix("样本")
            .map(|s| words[s.parse::<usize>().unwrap()])
            .unwrap_or("apple")
    };
    let mut last_receipt = Value::Null;
    for (index, q) in page["items"].as_array().unwrap().iter().enumerate() {
        if index == 0 {
            let hint = api(
                &s,
                &a,
                "GET",
                &format!(
                    "{path}/questions/{}/audio?accent=uk",
                    q["id"].as_str().unwrap()
                ),
                Value::Null,
            )
            .await;
            assert!(hint["phonetic"].is_string());
        }
        let answer = if [2, 5, 9].contains(&index) {
            "wrong"
        } else {
            key(q)
        };
        let r = api(&s, &a, "POST", &answer_path(&run), answer_body(q, answer)).await;
        assert_eq!(r["run"]["target_count"], 20);
        last_receipt = r;
    }
    continue_phase(&s, &a, &last_receipt["run"]).await;
    for _ in 0..4 {
        let remedy = api(
            &s,
            &a,
            "POST",
            &format!("{path}/remedies/next"),
            json!({"idempotency_key":Uuid::now_v7()}),
        )
        .await;
        assert_eq!(remedy["status"], "ready");
        let response = api(
            &s,
            &a,
            "POST",
            &format!(
                "{path}/remedies/{}/answers",
                remedy["remedy_id"].as_str().unwrap()
            ),
            json!({"idempotency_key":Uuid::now_v7(),"answer":key(&remedy["question"])}),
        )
        .await;
        assert_eq!(response["is_correct"], true);
    }
    let done = api(&s, &a, "GET", &path, Value::Null).await;
    let progress = &done["skill_progress"];
    for (field, n) in [
        ("main_total", 20),
        ("graded_count", 20),
        ("first_correct", 17),
        ("independent_correct", 16),
        ("corrected_count", 4),
    ] {
        assert_eq!(progress[field], n, "{progress}");
    }
    let day = api(
        &s,
        &a,
        "GET",
        &format!(
            "/api/v1/me/check-ins/{}",
            run["business_day"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(day["day"]["total"], 20, "{day}");
    assert_eq!(day["day"]["answered"], 20);
    let award = api(
        &s,
        &a,
        "GET",
        "/api/v1/me/coins/learning-rewards",
        Value::Null,
    )
    .await;
    assert_eq!(award["qualifying_units"], 10, "{award}");
    assert_eq!(award["status"], "awarded", "{award}");
    let grants:(i64,i64)=sqlx::query_as("SELECT count(*),sum(awarded_amount)::bigint FROM learning_reward_settlements WHERE user_id=$1 AND status='awarded'").bind(a.subject).fetch_one(&pool).await.unwrap();
    assert_eq!(grants, (1, 5));

    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_completions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn skill_snapshot_is_private_and_limits_new_plans(pool: PgPool) {
    let (mut state, auth, list) = fixture(&pool, 1).await;
    let mut b = preview_body(list, Some(20));
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"plan","question_types":["spelling"]});
    let preview = format!("{PLANS}/preview");
    assert_eq!(
        send(&state, &auth, "POST", &preview, b.clone(), true)
            .await
            .0,
        409
    );
    state.learning_skills_enabled = true;
    assert_ne!(
        send(&state, &auth, "POST", &preview, b.clone(), false)
            .await
            .0,
        200
    );
    let p = api(&state, &auth, "POST", &preview, b.clone()).await;
    let mut dup = b.clone();
    dup["skill_config"]["question_types"] = json!(["spelling", "spelling"]);
    assert_eq!(
        send(&state, &auth, "POST", &preview, dup, true).await.0,
        400
    );
    b["name"] = json!("新版本");
    b["idempotency_key"] = json!(Uuid::now_v7());
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    let task = api(&state, &auth, "POST", PLANS, b).await;
    let id = task["task"]["id"].as_str().unwrap();
    let (status, old) = send(&state, &auth, "GET", PLANS, Value::Null, false).await;
    assert_eq!(status, 200);
    assert_eq!(old["items"], json!([]));
    let (_, old) = send(
        &state,
        &auth,
        "GET",
        &format!("{PLANS}/featured"),
        Value::Null,
        false,
    )
    .await;
    assert_eq!(old["plan"], Value::Null);
    state.learning_skills_enabled = false;
    let run = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/{id}/runs"),
        start_body(None),
    )
    .await;
    let path = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let (_, stranger) = crate::account_deletion_support::setup_bound(&pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(stranger.subject)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        send(&state, &stranger, "GET", &path, Value::Null, true)
            .await
            .0,
        404
    );
    assert_eq!(
        send(
            &state,
            &stranger,
            "POST",
            &format!("{path}/remedies/next"),
            json!({"idempotency_key":Uuid::now_v7()}),
            true
        )
        .await
        .0,
        404
    );
}

#[sqlx::test]
async fn skill_recovery_preserves_answered_part_of_daily_budget(pool: PgPool) {
    let (mut s, a, list) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    for (i, word) in ["blue", "red", "green"].iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)")
    .bind(list).bind(json!({"word":word,"definition":format!("色彩{i}")})).bind((i+1)as i32).execute(&pool).await.unwrap();
    }
    let mut input = preview_body(list, Some(2));
    input["practice_mode"] = json!("skill_v1");
    input["skill_config"] = json!({"entry":"plan","question_types":["spelling"]});
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), input.clone()).await;
    input["name"] = json!("来源变化");
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let plan = api(&s, &a, "POST", PLANS, input).await;
    let path = format!("{PLANS}/{}", plan["task"]["id"].as_str().unwrap());
    let runs = format!("{path}/runs");
    let run = api(&s, &a, "POST", &runs, start_body(None)).await;
    let old = run["id"].as_str().unwrap();
    let page = api(
        &s,
        &a,
        "GET",
        &format!("/api/v1/me/learning-runs/{old}/questions"),
        Value::Null,
    )
    .await;
    api(
        &s,
        &a,
        "POST",
        &answer_path(&run),
        answer_body(&page["items"][0], "apple"),
    )
    .await;
    let deleted=sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND learning_membership_id=(SELECT source_membership_id FROM learning_questions WHERE id=$2)")
    .bind(list).bind(page["items"][1]["id"].as_str().unwrap().parse::<Uuid>().unwrap()).execute(&pool).await.unwrap();
    assert_eq!(deleted.rows_affected(), 1);
    let updated = api(&s, &a, "GET", &path, Value::Null).await;
    assert_eq!(updated["current_run"]["state"], "invalidated");
    assert_eq!(updated["today_available_count"], 1);
    let replacement = api(&s, &a, "POST", &runs, start_body(Some(old))).await;
    assert_eq!(replacement["target_count"], 1);
    let again = api(
        &s,
        &a,
        "GET",
        &format!("/api/v1/me/learning-runs/{old}"),
        Value::Null,
    )
    .await;
    assert_eq!(again["answered_count"], 1);
    assert_eq!(again["state"], "invalidated");
}

async fn frozen_daily(pool: &PgPool, spares: usize) -> (AppState, AuthUser, Uuid, Value, Value) {
    let (mut state, auth, list) = fixture(pool, 1).await;
    state.learning_skills_enabled = true;
    for (i, w) in ["sky", "bird", "leaf"].iter().take(spares).enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)").bind(list).bind(json!({"word":w,"definition":format!("样本{i}")})).bind(1+i as i32).execute(pool).await.unwrap();
    }
    let mut input = preview_body(list, Some(2));
    input["practice_mode"] = json!("skill_v1");
    input["skill_config"] = json!({"entry":"plan","question_types":["spelling"]});
    let preview = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/preview"),
        input.clone(),
    )
    .await;
    input["name"] = json!("冻结题量");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = api(&state, &auth, "POST", PLANS, input).await;
    let run = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        start_body(None),
    )
    .await;
    let items = api(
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
    api(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(&items["items"][0], "apple"),
    )
    .await;
    (state, auth, list, plan, run)
}
#[sqlx::test]
async fn skill_refresh_never_restarts_daily_budget(pool: PgPool) {
    let (s, a, _, plan, run) = frozen_daily(&pool, 3).await;
    let path = format!("{PLANS}/{}", plan["task"]["id"].as_str().unwrap());
    for _ in 0..2 {
        reconfirm(&s, &a, &path).await;
    }
    let detail = api(&s, &a, "GET", &path, Value::Null).await;
    assert_eq!(detail["today_available_count"], 1);
    let mut input = start_body(run["id"].as_str());
    input["expected_revision"] = detail["task"]["revision"].clone();
    let remaining = api(&s, &a, "POST", &format!("{path}/runs"), input).await;
    assert_eq!(remaining["target_count"], 1);
    let d = api(
        &s,
        &a,
        "GET",
        &format!(
            "/api/v1/me/check-ins/{}",
            run["business_day"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(d["day"]["total"], 2);
}
#[sqlx::test]
async fn skill_no_shortcut_to_check_in(pool: PgPool) {
    let (s, a, list, _, run) = frozen_daily(&pool, 1).await;
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND position=1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE wordlists SET revision=revision+1 WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let d = api(
        &s,
        &a,
        "GET",
        &format!(
            "/api/v1/me/check-ins/{}",
            run["business_day"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(d["day"]["total"], 2, "{d}");
    assert_eq!(d["day"]["answered"], 1);
    assert_ne!(d["day"]["status"], "completed");
}

#[sqlx::test]
async fn skill_preview_offers_unfinished_old_wordlist_run(pool: PgPool) {
    let (mut s, a, list) = fixture(&pool, 1).await;
    let mut input = preview_body(list, None);
    input["practice_mode"] = json!("adaptive_v1");
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), input.clone()).await;
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    input["name"] = json!("旧版练习");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["reuse_active"] = json!(true);
    let plan = api(&s, &a, "POST", PLANS, input).await;
    let run = api(
        &s,
        &a,
        "POST",
        &format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        start_body(None),
    )
    .await;
    s.learning_skills_enabled = true;
    let mut new = preview_body(list, None);
    new["practice_mode"] = json!("skill_v1");
    new["skill_config"] = json!({"entry":"wordlist","question_types":["spelling"]});
    let fresh = api(&s, &a, "POST", &format!("{PLANS}/preview"), new).await;
    assert_eq!(fresh["skill_preview"]["legacy_resume_run_id"], run["id"]);
}

async fn reconfirm(s: &AppState, a: &AuthUser, path: &str) {
    let detail = api(s, a, "GET", path, Value::Null).await;
    let mut input = json!({"after_cycle_id":detail["current_cycle"]["id"],"expected_revision":detail["task"]["revision"],"operation":"refresh_sources"});
    let p = api(
        s,
        a,
        "POST",
        &format!("{path}/cycles/preview"),
        input.clone(),
    )
    .await;
    input["preview_fingerprint"] = p["preview"]["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    api(s, a, "POST", &format!("{path}/cycles"), input).await;
}

#[sqlx::test]
async fn skill_direct_preview_matches_replacement_after_reconfirmation(pool: PgPool) {
    let (mut s, a, list) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    for i in 0..24u8 {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)")
   .bind(list).bind(json!({"word":format!("sample{}",char::from(b'a'+i)),"definition":format!("样本{i:02}")}))
   .bind(i32::from(i)+1).execute(&pool).await.unwrap();
    }
    let mut input = preview_body(list, None);
    input["practice_mode"] = json!("skill_v1");
    input["skill_config"] = json!({"entry":"wordlist","question_types":["spelling"]});
    let original = api(&s, &a, "POST", &format!("{PLANS}/preview"), input.clone()).await;
    assert_eq!(original["skill_preview"]["main_count"], 20);
    let mut b = input.clone();
    b["preview_fingerprint"] = original["preview_fingerprint"].clone();
    b["idempotency_key"] = json!(Uuid::now_v7());
    b["name"] = json!("直练剩余");
    let plan = api(&s, &a, "POST", PLANS, b).await;
    let path = format!("{PLANS}/{}", plan["task"]["id"].as_str().unwrap());
    let run = api(&s, &a, "POST", &format!("{path}/runs"), start_body(None)).await;
    let qs = api(
        &s,
        &a,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    for q in &qs["items"].as_array().unwrap()[..10] {
        api(&s, &a, "POST", &answer_path(&run), answer_body(q, "wrong")).await;
    }
    reconfirm(&s, &a, &path).await;
    let preview = api(&s, &a, "POST", &format!("{PLANS}/preview"), input).await;
    let detail = api(&s, &a, "GET", &path, Value::Null).await;
    let mut request = start_body(run["id"].as_str());
    request["expected_revision"] = detail["task"]["revision"].clone();
    let remaining = api(&s, &a, "POST", &format!("{path}/runs"), request).await;
    assert_eq!(remaining["target_count"], 10);
    assert_eq!(
        preview["skill_preview"]["main_count"],
        remaining["target_count"]
    );
    assert_eq!(detail["today_available_count"], remaining["target_count"]);
}

#[sqlx::test]
async fn skill_custom_choice_tracks_peer_edits(pool: PgPool) {
    let (mut s, a, list) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    // Keep this fixture custom-only so every question depends on all three peers.
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND entry_id IS NOT NULL")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let mut b = preview_body(list, None);
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"wordlist","question_types":["single_choice"]});
    for (i, (word, definition)) in [
        ("riverbank", "河岸"),
        ("moon", "月亮"),
        ("torch", "火把"),
        ("chair", "椅子"),
    ]
    .iter()
    .enumerate()
    {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)").bind(list).bind(json!({"word":word,"definition":definition})).bind(1+i as i32).execute(&pool).await.unwrap();
        if i == 2 {
            let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), b.clone()).await;
            assert_eq!(p["skill_preview"]["main_count"], 0);
            // The same word in another authorized list cannot supply a fourth option.
            let other=api(&s,&a,"POST","/api/v1/me/wordlists",json!({
              "name":"隔离错项","idempotency_key":Uuid::now_v7(),
              "items":[{"item_id":Uuid::now_v7(),"custom_word":{"word":"riverbank","definition":"河堤"},"private_note":""}]
            })).await;
            let mut mixed = b.clone();
            mixed["wordlist_ids"] = json!([list, other["id"]]);
            mixed["skill_config"]["entry"] = json!("plan");
            sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,5)").bind(list).bind(json!({"word":"pear","definition":"水果 pear"})).execute(&pool).await.unwrap();
            let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), mixed).await;
            assert_eq!(p["skill_preview"]["main_count"], 0, "{p}");
        }
    }
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), b.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 4, "{p}");
    let mut translation = b.clone();
    translation["skill_config"]["question_types"] = json!(["translation"]);
    let empty = api(&s, &a, "POST", &format!("{PLANS}/preview"), translation).await;
    assert_eq!(empty["can_create"], false);
    assert!(
        empty["skill_preview"]["exclusions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["reason"] == "missing_translation_example")
    );
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    b["name"] = json!("自定义词测试");
    b["idempotency_key"] = json!(Uuid::now_v7());
    let plan = api(&s, &a, "POST", PLANS, b).await;
    let id = plan["task"]["id"].as_str().unwrap();
    let run = api(
        &s,
        &a,
        "POST",
        &format!("{PLANS}/{id}/runs"),
        start_body(None),
    )
    .await;
    let url = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = api(&s, &a, "GET", &url, Value::Null).await;
    let q = &page["items"][0];
    let choice = &q["meaning_choice"];
    assert_eq!(choice["spelling"], "riverbank", "{page}");
    let correct = choice["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["definition"] == "河岸")
        .unwrap();
    let r = api(
        &s,
        &a,
        "POST",
        &answer_path(&run),
        answer_body(q, correct["option_id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(r["question"]["feedback"]["is_correct"], true, "{r}");
    sqlx::query("UPDATE wordlist_items SET custom_word=jsonb_set(custom_word,'{definition}','\"长凳\"') WHERE wordlist_id=$1 AND position=4").bind(list).execute(&pool).await.unwrap();
    let page = api(&s, &a, "GET", &url, Value::Null).await;
    assert_eq!(page["items"][0]["content_available"], false, "{page}");
    // Restore the changed peer, then remove a different one.
    sqlx::query("UPDATE wordlist_items SET custom_word=$2 WHERE wordlist_id=$1 AND position=4")
        .bind(list)
        .bind(json!({"word":"chair","definition":"椅子"}))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND position=3")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let page = api(&s, &a, "GET", &url, Value::Null).await;
    assert_eq!(page["items"][0]["content_available"], false);
}

async fn skill_form_entry(pool: &PgPool) -> Uuid {
    let sub:String=sqlx::query_scalar("SELECT s.code FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id WHERE p.code='verb' ORDER BY s.code LIMIT 1").fetch_one(pool).await.unwrap();
    wordlists_support::next::published_entry_with_draft(pool,"center",&["使居中"],None,|d|{
 let mut form=wordlists_support::next::form_editor("centre","center");
 let mut past=wordlists_support::next::form_editor("centred","centered");
 let mut binding=past["pos"][0]["forms"][0].take();
 binding["form_type"]=json!("past_tense");
 form["pos"][0]["pos"]=json!("verb");
 form["pos"][0]["form_groups"][0]["members"].as_array_mut().unwrap().push(json!({"id":Uuid::now_v7(),"form_id":binding["id"]}));
 form["pos"][0]["forms"].as_array_mut().unwrap().push(binding);
 form["contents"].as_array_mut().unwrap().push(past["contents"][0].take());
 d["form_editor"]=form;
 d["senses"][0]["part_of_speech"]=json!("verb");
 d["senses"][0]["sub_pos"]=json!(sub);
 let grammar=Uuid::now_v7();
 d["grammar_structures"]=json!([{"id":grammar,"part_of_speech":"verb","sub_pos":sub,"variants":[{"id":Uuid::now_v7(),"locale":"en-US","content":{"version":2,"text":"to center something","annotations":[]}},{"id":Uuid::now_v7(),"locale":"en-GB","content":{"version":2,"text":"to centre something","annotations":[]}}]}]);
 for def in d["senses"][0]["definitions"].as_array_mut().unwrap(){def.as_object_mut().unwrap().remove("grammar_unbound");def["grammar_structure_id"]=json!(grammar);}
 }).await
}

#[sqlx::test]
async fn skill_inflected_and_masked_spelling(pool: PgPool) {
    let (mut s, a, _) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    let entry = skill_form_entry(&pool).await;
    let (_, list) = account_deletion_support::call(
        &s,
        &a,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let mut list_id: Uuid = serde_json::from_value(list["id"].clone()).unwrap();
    for (variant, past, stem) in [("AmE", "centered", "center"), ("BrE", "centred", "centre")] {
        if variant == "BrE" {
            let (_, created) = account_deletion_support::call(
                &s,
                &a,
                "POST",
                "/api/v1/me/wordlists",
                wordlists_support::create_body(&[entry]),
            )
            .await;
            list_id = serde_json::from_value(created["id"].clone()).unwrap();
        }
        sqlx::query("UPDATE student_profiles SET english_variant=$2 WHERE user_id=$1")
            .bind(a.subject)
            .bind(variant)
            .execute(&pool)
            .await
            .unwrap();
        let mut b = preview_body(list_id, None);
        b["practice_mode"] = json!("skill_v1");
        b["skill_config"] = json!({"entry":"wordlist","question_types":["spelling"]});
        let mut found = vec![];
        for _ in 0..1 {
            let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), b.clone()).await;
            assert_eq!(p["skill_preview"]["goal_count"], 3, "{p}");
            b["preview_fingerprint"] = p["preview_fingerprint"].clone();
            b["name"] = json!("词形拼写");
            b["idempotency_key"] = json!(Uuid::now_v7());
            let plan = api(&s, &a, "POST", PLANS, b.clone()).await;
            let id = plan["task"]["id"].as_str().unwrap();
            let run = api(
                &s,
                &a,
                "POST",
                &format!("{PLANS}/{id}/runs"),
                start_body(None),
            )
            .await;
            let url = format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            );
            let page = api(&s, &a, "GET", &url, Value::Null).await;
            let mut last_receipt = Value::Null;
            for q in page["items"].as_array().unwrap() {
                let prompt = q["prompt"]["definition"].as_str().unwrap();
                let form = prompt.contains("过去式");
                let blank = prompt.contains("____");
                if form {
                    assert!(!q.to_string().contains(past));
                    found.push("form");
                }
                if blank {
                    assert!(!q.to_string().contains(stem));
                    found.push("frame");
                }
                if form || blank {
                    assert!(q.get("form_spelling").is_none());
                }
                let text = if form && variant == "AmE" { past } else { stem };
                let r = api(&s, &a, "POST", &answer_path(&run), answer_body(q, text)).await;
                last_receipt = r.clone();
                if form || blank {
                    assert_eq!(r["question"]["form_spelling"], true);
                }
                assert_eq!(r["is_correct"], !form || variant == "AmE", "{r}");
                if blank {
                    assert_eq!(
                        r["question"]["feedback"]["full_structure"],
                        format!("to {stem} something")
                    );
                }
            }
            continue_phase(&s, &a, &last_receipt["run"]).await;
            for k in ["idempotency_key", "preview_fingerprint", "name"] {
                b.as_object_mut().unwrap().remove(k);
            }
        }
        found.sort_unstable();
        assert_eq!(found, ["form", "frame"]);
    }
}

#[sqlx::test]
async fn skill_custom_uses_three_distinct_materials(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let (mut state, auth, list) = fixture(&pool, 1).await;
    state.learning_skills_enabled = true;
    let words = [
        ("riverbank", "河岸"),
        ("moon", "月亮"),
        ("torch", "火把"),
        ("chair", "椅子"),
        ("house", "房子"),
        ("bread", "面包"),
    ];
    for (i, (word, definition)) in words.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)").bind(list).bind(json!({"word":word,"definition":definition})).bind(1+i as i32).execute(&pool).await.unwrap();
    }
    practice_custom_days(&state, &auth, list, &words, &pool, 3).await;
}

#[sqlx::test]
async fn skill_custom_review_keeps_platform_homograph_excluded(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let (mut state, auth, list) = fixture(&pool, 1).await;
    state.learning_skills_enabled = true;
    let entry = wordlists_support::next::published_entry(&pool, "bat", &["球棒"]).await;
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,entry_id,position) VALUES($1,$2,$2,1)",
    )
    .bind(list)
    .bind(entry)
    .execute(&pool)
    .await
    .unwrap();
    let words = [
        ("bat", "蝙蝠"),
        ("club", "球棒"),
        ("moon", "月亮"),
        ("torch", "火把"),
    ];
    for (i, (word, definition)) in words.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)")
            .bind(list).bind(json!({"word":word,"definition":definition})).bind(2+i as i32).execute(&pool).await.unwrap();
    }
    practice_custom_days(&state, &auth, list, &words, &pool, 2).await;
}

async fn practice_custom_days(
    state: &AppState,
    auth: &AuthUser,
    list: Uuid,
    words: &[(&str, &str)],
    pool: &PgPool,
    days: i32,
) {
    let mut b = preview_body(list, Some(10));
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"plan","question_types":["single_choice"]});
    let p = api(state, auth, "POST", &format!("{PLANS}/preview"), b.clone()).await;
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    b["idempotency_key"] = json!(Uuid::now_v7());
    b["name"] = json!("多日辨义");
    let plan = api(state, auth, "POST", PLANS, b).await;
    let url = format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap());
    for day in 1..=days {
        let run = api(state, auth, "POST", &url, start_body(None)).await;
        let page = api(
            state,
            auth,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        assert_eq!(page["items"].as_array().unwrap().len(), words.len());
        for q in page["items"].as_array().unwrap() {
            let choice = &q["meaning_choice"];
            if choice["spelling"] == "bat" {
                assert!(
                    choice["options"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|o| o["definition"] != "球棒"),
                    "day {day}: {choice}"
                );
            }
            let (_, zh) = words
                .iter()
                .find(|(w, _)| choice["spelling"] == *w)
                .unwrap();
            let correct = choice["options"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["definition"] == *zh)
                .unwrap();
            api(
                state,
                auth,
                "POST",
                &answer_path(&run),
                answer_body(q, correct["option_id"].as_str().unwrap()),
            )
            .await;
        }
        if days == 3 {
            let rows:i64=sqlx::query_scalar("SELECT count(*) FROM learning_skill_recognition WHERE cardinality(history)=$1 AND days=$2").bind(day).bind(if day==3 {2_i16} else {1_i16}).fetch_one(pool).await.unwrap();
            assert_eq!(rows, 6);
        }
        sqlx::query("UPDATE plan_clock.instant SET at=at+interval '1 day'")
            .execute(pool)
            .await
            .unwrap();
    }
}

#[sqlx::test]
async fn skill_pending_translation_is_not_a_reward_or_weak_answer(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    sqlx::query("UPDATE plan_clock.instant SET at=statement_timestamp()-interval '1 day'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../ops/enable-learning-rewards.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE plan_clock.instant SET at=statement_timestamp()")
        .execute(&pool)
        .await
        .unwrap();
    let (mut s, a, _) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    let entry = crate::translation::skill_translation_entry(&pool, &s).await;
    let (_, list) = account_deletion_support::call(
        &s,
        &a,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    let list: Uuid = serde_json::from_value(list["id"].clone()).unwrap();
    let mut b = preview_body(list, Some(1));
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"plan","question_types":["translation"]});
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), b.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 3);
    b["name"] = json!("翻译首答待确认");
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    b["idempotency_key"] = json!(Uuid::now_v7());
    let plan = api(&s, &a, "POST", PLANS, b).await;
    let task = plan["task"]["id"].as_str().unwrap();
    let run = api(
        &s,
        &a,
        "POST",
        &format!("{PLANS}/{task}/runs"),
        start_body(None),
    )
    .await;
    let path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let qs = api(&s, &a, "GET", &path, Value::Null).await;
    let route = format!(
        "{path}/{}/translation",
        qs["items"][0]["id"].as_str().unwrap()
    );
    let pending=api(&s,&a,"POST",&route,json!({"idempotency_key":Uuid::now_v7(),"action":"submit","answer":"Place the artwork in the middle."})).await;
    assert_eq!(pending["question"]["translation"]["stage"], "review");
    let mut done = api(
        &s,
        &a,
        "POST",
        &route,
        json!({"idempotency_key":Uuid::now_v7(),"action":"reveal"}),
    )
    .await;
    for q in qs["items"].as_array().unwrap().iter().skip(1) {
        done = api(
            &s,
            &a,
            "POST",
            &format!("{path}/{}/translation", q["id"].as_str().unwrap()),
            json!({"idempotency_key":Uuid::now_v7(),"action":"reveal"}),
        )
        .await;
    }
    let done = continue_phase(&s, &a, &done["run"]).await;
    assert_eq!(done["state"], "completed");
    assert_eq!(done["skill_progress"]["ungraded_count"], 1);
    let award = api(
        &s,
        &a,
        "GET",
        "/api/v1/me/coins/learning-rewards",
        Value::Null,
    )
    .await;
    assert_eq!(award["qualifying_units"], 1, "{award}");
    let mut weak = preview_body(list, None);
    weak["practice_mode"] = json!("skill_v1");
    weak["skill_config"] = json!({"entry":"wordlist","question_types":["translation","spelling"]});
    weak["weak_from_run_id"] = run["id"].clone();
    let preview = api(&s, &a, "POST", &format!("{PLANS}/preview"), weak).await;
    assert_eq!(preview["skill_preview"]["main_count"], 2, "{preview}");
}

#[sqlx::test]
async fn skill_custom_mixed_options(pool: PgPool) {
    let (mut s, a, list) = fixture(&pool, 1).await;
    s.learning_skills_enabled = true;
    let mut b = preview_body(list, None);
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"wordlist","question_types":["single_choice"]});
    for (i, (word, definition)) in [("riverbank", "河岸"), ("moon", "月亮"), ("torch", "火把")]
        .iter()
        .enumerate()
    {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)").bind(list).bind(json!({"word":word,"definition":definition})).bind(1+i as i32).execute(&pool).await.unwrap();
    }
    let p = api(&s, &a, "POST", &format!("{PLANS}/preview"), b.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 3, "{p}");
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    b["name"] = json!("混合词表");
    b["idempotency_key"] = json!(Uuid::now_v7());
    let plan = api(&s, &a, "POST", PLANS, b).await;
    let id = plan["task"]["id"].as_str().unwrap();
    let run = api(
        &s,
        &a,
        "POST",
        &format!("{PLANS}/{id}/runs"),
        start_body(None),
    )
    .await;
    let url = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = api(&s, &a, "GET", &url, Value::Null).await;
    let q = &page["items"][0];
    let choice = &q["meaning_choice"];
    assert_eq!(choice["custom"], true, "{page}");
    let opts = choice["options"].as_array().unwrap();
    assert_eq!(opts.len(), 4);
    let wrong = opts
        .iter()
        .find(|v| v["definition"] == "第0个中文释义")
        .unwrap();
    let r = api(
        &s,
        &a,
        "POST",
        &answer_path(&run),
        answer_body(q, wrong["option_id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(r["question"]["feedback"]["is_correct"], false, "{r}");
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND entry_id IS NOT NULL")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let page = api(&s, &a, "GET", &url, Value::Null).await;
    assert_eq!(page["items"][1]["content_available"], false, "{page}");
}

#[sqlx::test]
async fn skill_custom_requires_three_distinct_list_words(pool: PgPool) {
    let (mut s, a, list) = fixture(&pool, 3).await;
    s.learning_skills_enabled = true;
    let mut b = preview_body(list, None);
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"wordlist","question_types":["single_choice"]});
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,1)")
        .bind(list).bind(json!({"word":"riverbank","definition":"河岸"})).execute(&pool).await.unwrap();
    let path = format!("{PLANS}/preview");
    // Three senses of apple are still only one word.
    let p = api(&s, &a, "POST", &path, b.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 0, "{p}");
    let moon = wordlists_support::next::published_entry(&pool, "moon", &["月亮"]).await;
    let torch = wordlists_support::next::published_entry(&pool, "torch", &["火把"]).await;
    let other = api(
        &s,
        &a,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[moon, torch]),
    )
    .await;
    let mut mixed = b.clone();
    mixed["skill_config"]["entry"] = json!("plan");
    mixed["wordlist_ids"] = json!([list, other["id"]]);
    let p = api(&s, &a, "POST", &path, mixed).await;
    assert_eq!(p["skill_preview"]["main_count"], 0, "{p}");
    for (i, entry) in [moon, torch].iter().enumerate() {
        sqlx::query(
            "INSERT INTO wordlist_items(wordlist_id,item_id,entry_id,position) VALUES($1,$2,$2,$3)",
        )
        .bind(list)
        .bind(entry)
        .bind(2 + i as i32)
        .execute(&pool)
        .await
        .unwrap();
    }
    let p = api(&s, &a, "POST", &path, b).await;
    assert_eq!(p["skill_preview"]["main_count"], 1, "{p}");
}

#[path = "skills/pre_a1.rs"]
mod pre_a1;
