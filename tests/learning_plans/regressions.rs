use super::*;
use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use tower::ServiceExt;

#[sqlx::test]
async fn featured_plan_matches_the_first_startable_visible_card(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let path = "/api/v1/me/learning-plans/featured";
    let (status, empty) = request(&state, &auth, "GET", path, Value::Null).await;
    assert_eq!(status, 200, "{empty}");
    assert_eq!(empty, json!({"plan":null}));
    let (long, _) = create_plan(&state, &auth, list, None).await;
    let (daily, _) = create_plan(&state, &auth, list, Some(1)).await;
    let run = open(&state, &auth, &daily).await;
    let (status, active) = request(&state, &auth, "GET", path, Value::Null).await;
    assert_eq!(status, 200, "{active}");
    assert_eq!(active["plan"]["task"]["id"], daily["task"]["id"]);
    assert_eq!(active["plan"]["current_run"]["id"], run["id"]);
    assert!(active["plan"].get("sources").is_none());
    answer_n(&state, &auth, &run, 1).await;
    let (_, next) = request(&state, &auth, "GET", path, Value::Null).await;
    assert_eq!(next["plan"]["task"]["id"], long["task"]["id"]);
    assert_eq!(next["plan"]["current_cycle"]["total_count"], 2);
    let other = open(&state, &auth, &long).await;
    answer_n(&state, &auth, &other, 2).await;
    let (_, fallback) = request(&state, &auth, "GET", path, Value::Null).await;
    assert_eq!(fallback["plan"]["task"]["id"], daily["task"]["id"]);
    assert_eq!(fallback["plan"]["can_start"], false);
    assert_eq!(fallback["plan"]["current_run"]["answered_count"], 1);
}

#[sqlx::test]
async fn wordlist_practice_is_resumable_but_not_a_personal_task(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let (manual, mut body) = create_plan(&state, &auth, list, None).await;
    // Same name, wordlist and settings as the manually created long-term task.
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["reuse_active"] = json!(true);
    let path = "/api/v1/me/learning-plans";
    let (status, practice) = request(&state, &auth, "POST", path, body).await;
    assert_eq!(status, 200, "{practice}");
    assert_ne!(practice["task"]["id"], manual["task"]["id"]);
    let run = open(&state, &auth, &practice).await;
    answer_n(&state, &auth, &run, 1).await;

    let (status, page) = request(
        &state,
        &auth,
        "GET",
        &format!("{path}?state=active&page_size=1"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["pagination"]["total"], 1);
    assert_eq!(page["items"][0]["task"]["id"], manual["task"]["id"]);

    let (status, home) = request(
        &state,
        &auth,
        "GET",
        &format!("{path}/featured"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{home}");
    assert_eq!(home["plan"]["current_run"]["id"], run["id"]);
    assert_eq!(home["plan"]["current_run"]["answered_count"], 1);

    let id = practice["task"]["id"].as_str().unwrap();
    let (status, archived) = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/{id}/archive"),
        json!({"expected_revision":practice["task"]["revision"]}),
    )
    .await;
    assert_eq!(status, 200, "{archived}");
    let (status, page) = request(
        &state,
        &auth,
        "GET",
        &format!("{path}?state=archived"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["pagination"]["total"], 0);
    assert_eq!(page["items"], json!([]));
}

#[sqlx::test]
async fn featured_skips_a_plan_archived_after_page_selection(pool: PgPool) {
    let (mut state, auth, list) = fixture(&pool, 2).await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let id: Uuid = serde_json::from_value(plan["task"]["id"].clone()).unwrap();
    state.pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let reader = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    // The page can still see the active version. The detail read must recheck
    // the committed state after waiting for the task row lock.
    let mut archive = pool.begin().await.unwrap();
    sqlx::query("UPDATE learning_tasks SET state='archived',revision=revision+1 WHERE id=$1")
        .bind(id)
        .execute(&mut *archive)
        .await
        .unwrap();
    let ((status, featured), ()) = tokio::join!(
        request(
            &state,
            &auth,
            "GET",
            "/api/v1/me/learning-plans/featured",
            Value::Null
        ),
        async {
            crate::account_deletion_support::blocked(&pool, reader).await;
            archive.commit().await.unwrap();
        }
    );
    assert_eq!(status, 200, "{featured}");
    assert_eq!(featured, json!({"plan":null}));
    assert_eq!(get(&state, &auth, &plan).await["task"]["state"], "archived");
    state.pool.close().await;
}

#[sqlx::test]
async fn cycle_creation_inserts_units_as_a_batch(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 32).await;
    sqlx::raw_sql(
        "CREATE SEQUENCE unit_statements;
         CREATE FUNCTION count_unit_inserts() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM nextval('unit_statements'); RETURN NULL; END $$;
         CREATE TRIGGER count_inserts AFTER INSERT ON learning_cycle_units
         FOR EACH STATEMENT EXECUTE FUNCTION count_unit_inserts()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    assert_eq!(plan["current_cycle"]["total_count"], 32);
    let statements: i64 = sqlx::query_scalar("SELECT last_value FROM unit_statements")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(statements, 1);
}

#[sqlx::test]
async fn plan_reads_can_overlap_a_wordlist_library_reader(pool: PgPool) {
    let (mut state, auth, list) = fixture(&pool, 2).await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let id = plan["task"]["id"].as_str().unwrap();
    let options = (*pool.connect_options())
        .clone()
        .options([("lock_timeout", "250ms")]);
    state.pool = sqlx::PgPool::connect_with(options).await.unwrap();

    // The library holds this lock while reading the student's folders.
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR SHARE")
        .bind(auth.subject)
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let path = "/api/v1/me/learning-plans";
    let preview = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        preview_body(list, None),
    )
    .await;
    let page = request(
        &state,
        &auth,
        "GET",
        &format!("{path}?page=1&page_size=20&state=active"),
        Value::Null,
    )
    .await;
    let detail = request(&state, &auth, "GET", &format!("{path}/{id}"), Value::Null).await;
    reader.rollback().await.unwrap();
    state.pool.close().await;

    assert_eq!(
        [preview.0.as_u16(), page.0.as_u16(), detail.0.as_u16()],
        [200; 3]
    );
    assert_eq!(preview.1["eligible_count"], 2);
    assert_eq!(page.1["items"][0]["task"]["id"], id);
    assert_eq!(detail.1["current_cycle"]["available_remaining_count"], 2);
}

#[sqlx::test]
async fn batch_reads_do_not_invert_spelling_resume_task_locks(pool: PgPool) {
    use std::time::Duration;
    let (state, auth, list) = fixture(&pool, 2).await;
    let (older, _) = create_plan(&state, &auth, list, None).await;
    let (newer, _) = create_plan(&state, &auth, list, None).await;
    let older: Uuid = serde_json::from_value(older["task"]["id"].clone()).unwrap();
    let newer: Uuid = serde_json::from_value(newer["task"]["id"].clone()).unwrap();

    // Pause a newest-first resume after it acquires its first task lock.
    let mut resume = pool.begin().await.unwrap();
    let pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM learning_tasks WHERE id=$1 FOR UPDATE")
            .bind(newer)
            .fetch_one(&mut *resume)
            .await
            .unwrap();
    let page = tokio::spawn(async move {
        request(
            &state,
            &auth,
            "GET",
            "/api/v1/me/learning-plans",
            Value::Null,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                 AND $1=ANY(pg_blocking_pids(pid)))",
            )
            .bind(pid)
            .fetch_one(&pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("list must wait on the newer task");
    let second_lock = sqlx::query("SELECT id FROM learning_tasks WHERE id=$1 FOR UPDATE NOWAIT")
        .bind(older)
        .fetch_one(&mut *resume)
        .await;
    resume.rollback().await.unwrap();
    let (status, result) = page.await.unwrap();
    second_lock.expect("resume must be free to lock the older task while the list waits");
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
}

#[sqlx::test]
async fn interleaved_plan_sources_keep_each_runs_progress_and_page_order(pool: PgPool) {
    let (state, auth, first) = fixture(&pool, 3).await;
    let entry = list_entry(&pool, first).await;
    let (status, other) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        crate::wordlists_support::create_body(&[entry]),
    )
    .await;
    assert_eq!(status, 200, "{other}");
    let second = serde_json::from_value(other["id"].clone()).unwrap();
    let (oldest, _) = create_plan(&state, &auth, first, Some(2)).await;
    let run = open(&state, &auth, &oldest).await;
    answer_n(&state, &auth, &run, 1).await;
    let (middle, _) = create_plan(&state, &auth, second, None).await;
    let (newest, _) = create_plan(&state, &auth, first, None).await;
    let (status, page) = request(
        &state,
        &auth,
        "GET",
        "/api/v1/me/learning-plans?page=1&page_size=3&state=active",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["pagination"]["total"], 3);
    for (index, plan) in [newest, middle, oldest].iter().enumerate() {
        let card = &page["items"][index];
        assert_eq!(card["task"]["id"], plan["task"]["id"]);
        assert_eq!(card["sources"][0]["id"], plan["task"]["wordlist_ids"][0]);
    }
    assert!(page["items"][0]["current_run"].is_null());
    assert_eq!(page["items"][0]["today_available_count"], 3);
    assert_eq!(page["items"][2]["current_run"]["id"], run["id"]);
    assert_eq!(page["items"][2]["current_cycle"]["covered_count"], 1);
    assert_eq!(page["items"][2]["today_available_count"], 1);
}

#[sqlx::test]
async fn completed_historical_answers_remain_visible_and_immutable(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let run = open(&state, &auth, &plan).await;
    let page = questions(&state, &auth, &run).await;
    let input = answer_body(&page["items"][0], "apple");
    let answer = call(&state, &auth, "POST", &answer_path(&run), input.clone()).await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    let run_id: Uuid = run["id"].as_str().unwrap().parse().unwrap();
    let before: (Uuid, String, bool, String) = sqlx::query_as("SELECT id,submitted_answer,is_correct,grading_version FROM learning_answers WHERE run_id=$1").bind(run_id).fetch_one(&pool).await.unwrap();
    // Model an already completed batch created before the Chinese-only generation rule.
    sqlx::query("UPDATE learning_questions SET prompt_snapshot=jsonb_set(prompt_snapshot,'{definition}','\"a round fruit\"') WHERE run_id=$1").bind(run_id).execute(&pool).await.unwrap();
    let history = questions(&state, &auth, &run).await;
    assert_eq!(history["items"][0]["prompt"]["definition"], "a round fruit");
    assert_eq!(history["items"][0]["feedback"]["is_correct"], true);
    let replay = call(&state, &auth, "POST", &answer_path(&run), input).await;
    assert_eq!(replay.0, 200, "{}", replay.1);
    assert_eq!(replay.1["answer_id"], answer.1["answer_id"]);
    let after: (Uuid, String, bool, String) = sqlx::query_as("SELECT id,submitted_answer,is_correct,grading_version FROM learning_answers WHERE run_id=$1").bind(run_id).fetch_one(&pool).await.unwrap();
    assert_eq!(after, before);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT prompt_snapshot->>'definition' FROM learning_questions WHERE run_id=$1"
        )
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "a round fruit"
    );
}

#[sqlx::test]
async fn direct_practice_reuse_is_atomic_and_replay_survives_scope_changes(pool: PgPool) {
    let (state, auth, original) = fixture(&pool, 1).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(original)
            .fetch_one(&pool)
            .await
            .unwrap();
    let saved = call(&state, &auth, "POST", "/api/v1/me/wordlists", json!({"idempotency_key":Uuid::now_v7(),"name":"原子续练","items":[{"entry_id":entry,"private_note":""},{"item_id":Uuid::now_v7(),"custom_word":{"word":"teach","definition":"教；教授"},"private_note":""}]})).await;
    assert_eq!(saved.0, 200, "{}", saved.1);
    let list: Uuid = saved.1["id"].as_str().unwrap().parse().unwrap();
    let mut body = preview_body(list, None);
    body["practice_mode"] = json!("mastery_v1");
    let p = request(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(p.0, 200, "{}", p.1);
    body["reuse_active"] = json!(true);
    body["name"] = json!("原子续练");
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    let mut second = body.clone();
    second["idempotency_key"] = json!(Uuid::now_v7());
    let (a, b) = tokio::join!(
        request(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-plans",
            body.clone()
        ),
        request(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-plans",
            second.clone()
        )
    );
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(b.0, 200, "{}", b.1);
    let task = a.1["task"]["id"].as_str().unwrap();
    assert_eq!(a.1["task"]["id"], b.1["task"]["id"]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_tasks")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    let opened = request(
        &state,
        &auth,
        "POST",
        &format!("/api/v1/me/learning-plans/{task}/runs"),
        start_body(None),
    )
    .await;
    assert_eq!(opened.0, 200, "{}", opened.1);
    let run = opened.1;
    let page = request(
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
    assert_eq!(page.1["items"].as_array().unwrap().len(), 2);
    let answered = request(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(&page.1["items"][0], "apple"),
    )
    .await;
    assert_eq!(answered.0, 200, "{}", answered.1);
    let mut third = body.clone();
    third["idempotency_key"] = json!(Uuid::now_v7());
    let resumed = request(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans",
        third.clone(),
    )
    .await;
    assert_eq!(resumed.0, 200, "{}", resumed.1);
    assert_eq!(resumed.1["current_run"]["id"], run["id"]);
    assert_eq!(resumed.1["current_run"]["answered_count"], 1);
    sqlx::query("UPDATE wordlists SET revision=revision+1 WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let replay = request(&state, &auth, "POST", "/api/v1/me/learning-plans", third).await;
    assert_eq!(replay.0, 200, "{}", replay.1);
    assert_eq!(replay.1["task"]["id"], a.1["task"]["id"]);
    let mut preview = preview_body(list, None);
    preview["practice_mode"] = json!("mastery_v1");
    let updated = request(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview.clone(),
    )
    .await;
    preview["reuse_active"] = json!(true);
    preview["idempotency_key"] = json!(Uuid::now_v7());
    preview["name"] = json!("新范围");
    preview["preview_fingerprint"] = updated.1["preview_fingerprint"].clone();
    let new = request(&state, &auth, "POST", "/api/v1/me/learning-plans", preview).await;
    assert_eq!(new.0, 200, "{}", new.1);
    assert_ne!(new.1["task"]["id"], a.1["task"]["id"]);
    assert!(
        sqlx::raw_sql(include_str!(
            "../../migrations/20261102010000_practice_configuration.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_tasks")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
}

#[sqlx::test]
async fn unused_practice_configuration_migration_roundtrips(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../../migrations/20261102010000_practice_configuration.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261102010000_practice_configuration.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_plan_reuse_receipts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

async fn request(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
) -> (axum::http::StatusCode, Value) {
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", 0)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header(
                    "X-TSZ-Learning-Capabilities",
                    "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,adaptive-wordlist-v1",
                )
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn mixed_plan(state: &AppState, auth: &AuthUser, list: Uuid) -> Value {
    let mut body = preview_body(list, None);
    body["question_type"] = json!("choice_zh_to_en");
    let p = request(
        state,
        auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(p.0, 200, "{}", p.1);
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["name"] = json!("双题型回归");
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let p = request(state, auth, "POST", "/api/v1/me/learning-plans", body).await;
    assert_eq!(p.0, 200, "{}", p.1);
    p.1
}

#[sqlx::test]
async fn mixed_spelling_answers_update_spelling_memory(pool: PgPool) {
    let (mut state, auth, list) = fixture(&pool, 1).await;
    state.learning_memory_enabled = true;
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled) VALUES($1,true)")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let plan = mixed_plan(&state, &auth, list).await;
    let opened = request(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            plan["task"]["id"].as_str().unwrap()
        ),
        start_body(None),
    )
    .await;
    assert_eq!(opened.0, 200, "{}", opened.1);
    let run = opened.1;
    let page = request(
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
    assert!(page.1["items"][0].get("options").is_none());
    let valid: bool = sqlx::query_scalar("SELECT NOT (answer_snapshot->>'wordlist_fallback')::boolean FROM learning_questions WHERE run_id=$1")
        .bind(run["id"].as_str().unwrap().parse::<Uuid>().unwrap()).fetch_one(&pool).await.unwrap();
    assert!(valid);
    let answered = request(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(&page.1["items"][0], "apple"),
    )
    .await;
    assert_eq!(answered.0, 200, "{}", answered.1);
    assert_eq!(answered.1["is_correct"], true);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM learning_memory_events WHERE effect='initial_correct'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
}

#[sqlx::test]
async fn custom_questions_reject_reversed_languages_and_answer_leaks(pool: PgPool) {
    let (state, auth, _) = fixture(&pool, 1).await;
    let items = [("苹果", "apple"), ("苹果", "苹果"), ("apple", "苹果 apple"), ("teach", "教；教授")]
        .map(|(word, definition)| json!({"item_id":Uuid::now_v7(),"custom_word":{"word":word,"definition":definition},"private_note":""}));
    let saved = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        json!({"idempotency_key":Uuid::now_v7(),"name":"原文保留，学习校验","items":items}),
    )
    .await;
    assert_eq!(saved.0, 200, "{}", saved.1);
    let id: Uuid = saved.1["id"].as_str().unwrap().parse().unwrap();
    let preview = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview_body(id, None),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 1, "{}", preview.1);
    assert_eq!(preview.1["exclusions"]["no_chinese_definition"], 1);
    assert_eq!(preview.1["exclusions"]["no_base_form"], 1);
    assert_eq!(preview.1["exclusions"]["answer_in_prompt"], 1);
    let (plan, _) = create_plan(&state, &auth, id, None).await;
    let run = open(&state, &auth, &plan).await;
    let page = questions(&state, &auth, &run).await;
    assert_eq!(page["items"][0]["prompt"]["definition"], "教；教授");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM wordlist_items WHERE wordlist_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        4
    );
}

#[sqlx::test]
async fn english_levels_do_not_displace_eligible_chinese_definitions(pool: PgPool) {
    use tsz_rust::learning_tasks::{
        dto::LearningContext,
        question::{LearningSource, build_candidates, build_wordlist_candidates},
    };
    let (_, _, list) = fixture(&pool, 1).await;
    let (entry, publication, mut snapshot): (Uuid, Uuid, Value) = sqlx::query_as("SELECT p.entry_id,p.publication_id,p.snapshot FROM wordlist_items i JOIN learning_source.current_publications p USING(entry_id) WHERE i.wordlist_id=$1")
        .bind(list).fetch_one(&pool).await.unwrap();
    let mut english = snapshot["meanings"]["pos"][0]["senses"][0]["definitions"][0].clone();
    english.as_object_mut().unwrap().remove("content_id");
    english["id"] = json!(Uuid::now_v7());
    english["definition_mode"] = json!("en_definition");
    english["level"] = json!("A2");
    english["content"] = json!({"mode":"unified","common":{"id":Uuid::now_v7(),"origin":"manual","value":{"version":1,"text":"a round fruit","spans":[],"liaisons":[]}}});
    snapshot["meanings"]["pos"][0]["senses"][0]["definitions"]
        .as_array_mut()
        .unwrap()
        .push(english);
    let source = LearningSource {
        wordlist_id: list,
        revision: 1,
        membership_id: Uuid::now_v7(),
        public_generation: None,
        entry_id: entry,
        archive_generation: 1,
        publication_id: publication,
        content: tsz_rust::lexicon::published::PublishedContentV3 {
            excluded_form_ids: Default::default(),
            forms: serde_json::from_value(snapshot["forms"].take()).unwrap(),
            meanings: serde_json::from_value(snapshot["meanings"].take()).unwrap(),
        },
    };
    let context = LearningContext {
        cefr_level: "A2".into(),
        english_variant: "BrE".into(),
    };
    let sources = [source];
    assert_eq!(
        build_candidates(&sources, &context)
            .unwrap()
            .candidates
            .len(),
        1
    );
    assert!(
        !build_wordlist_candidates(&sources, &context)
            .unwrap()
            .candidates[0]
            .answer
            .wordlist_fallback
    );
}

#[sqlx::test]
async fn platform_wordlist_questions_do_not_reveal_the_english_answer(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let entry = list_entry(&pool, list).await;
    crate::wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][0]["definitions"][0]["text"] = json!("苹果 apple");
    })
    .await;
    let p = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview_body(list, None),
    )
    .await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["eligible_count"], 0);
    assert_eq!(p.1["exclusions"]["answer_in_prompt"], 1);
}

#[sqlx::test]
async fn previously_queued_english_prompts_cannot_create_new_questions(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let cycle: Uuid = plan["current_cycle"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    sqlx::query("UPDATE learning_cycle_units SET prompt_snapshot=jsonb_set(prompt_snapshot,'{definition}','\"a round fruit\"') WHERE cycle_id=$1").bind(cycle).execute(&pool).await.unwrap();
    let response = call(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            plan["task"]["id"].as_str().unwrap()
        ),
        start_body(None),
    )
    .await;
    assert_eq!(response.0, 409, "{}", response.1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_questions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT prompt_snapshot->>'definition' FROM learning_cycle_units WHERE cycle_id=$1"
        )
        .bind(cycle)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "a round fruit"
    );
}

#[sqlx::test]
async fn old_invalid_unanswered_content_is_hidden_without_rewriting_history(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let run = open(&state, &auth, &plan).await;
    let run_id: Uuid = run["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE learning_questions SET prompt_snapshot=jsonb_set(prompt_snapshot,'{definition}','\"a round fruit\"') WHERE run_id=$1").bind(run_id).execute(&pool).await.unwrap();
    let page = questions(&state, &auth, &run).await;
    assert_eq!(page["items"][0]["content_available"], false);
    assert!(page["items"][0]["prompt"].is_null());
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&page["items"][0], "apple")
        )
        .await
        .0,
        409
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT prompt_snapshot->>'definition' FROM learning_questions WHERE run_id=$1"
        )
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "a round fruit"
    );
}

#[sqlx::test]
async fn direct_spelling_resumes_an_unfinished_legacy_handwriting_run(pool: PgPool) {
    use tsz_rust::learning_tasks::plans::{self, dto::*};
    let (state, auth, list) = fixture(&pool, 1).await;
    let path = "/api/v1/me/learning-plans";
    let mut body = json!({"question_type":"handwriting_zh_to_en","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null});
    // Seed a task as it was saved when the legacy recognizer was available.
    let old_preview = plans::preview(
        &pool,
        &auth,
        serde_json::from_value::<PreviewLearningPlan>(body.clone()).unwrap(),
    )
    .await
    .unwrap();
    body["reuse_active"] = json!(true);
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["name"] = json!("旧手写练习");
    body["preview_fingerprint"] = json!(old_preview.preview_fingerprint);
    let old_plan = plans::create(
        &pool,
        &auth,
        serde_json::from_value::<CreateLearningPlan>(body.clone()).unwrap(),
        false,
    )
    .await
    .unwrap();
    let opened = request_with_handwriting(
        &state,
        &auth,
        "POST",
        &format!("{path}/{}/runs", old_plan.task.id),
        start_body(None),
    )
    .await;
    assert_eq!(opened.0, 200, "{}", opened.1);
    body.as_object_mut().unwrap().remove("question_type");
    let unified = serde_json::from_value::<CreateLearningPlan>(body.clone()).unwrap();
    let preview = plans::preview(&pool, &auth, unified.preview())
        .await
        .unwrap();
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = json!(preview.preview_fingerprint);
    let reused =
        request_with_learning_capabilities(&state, &auth, "POST", path, body.clone(), true).await;
    assert_eq!(reused.0, 200, "{}", reused.1);
    assert_eq!(reused.1["task"]["id"], json!(old_plan.task.id));
    assert_eq!(reused.1["current_run"]["id"], opened.1["id"]);

    body["idempotency_key"] = json!(Uuid::now_v7());
    let old_client = request_with_handwriting(&state, &auth, "POST", path, body).await;
    assert_eq!(old_client.0, 200, "{}", old_client.1);
    assert_ne!(old_client.1["task"]["id"], json!(old_plan.task.id));
}

#[sqlx::test]
async fn spelling_question_can_reach_recognition_without_changing_text_grading(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let run = open(&state, &auth, &plan).await;
    let page = questions(&state, &auth, &run).await;
    let q = &page["items"][0];
    let ink_path = format!(
        "/api/v1/me/learning-runs/{}/questions/{}/handwriting",
        run["id"].as_str().unwrap(),
        q["id"].as_str().unwrap()
    );
    let ink = json!({"strokes":[[{"x":10,"y":10,"t":0},{"x":15,"y":25,"t":42}]]});
    // Authorization passes even though the fixture deliberately has no recognizer.
    let result = request_with_handwriting(&state, &auth, "POST", &ink_path, ink.clone()).await;
    assert_eq!(result.0, 503, "{}", result.1);
    let result = request(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(q, "apple"),
    )
    .await;
    assert_eq!(result.0, 200, "{}", result.1);
    assert_eq!(result.1["is_correct"], true);
    let result = request_with_handwriting(&state, &auth, "POST", &ink_path, ink).await;
    assert_eq!(result.0, 409, "{}", result.1);
}

#[sqlx::test]
async fn handwriting_plan_keeps_text_grading_and_requires_ownership_for_recognition(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let mut body = preview_body(list, None);
    body["question_type"] = json!("handwriting_zh_to_en");
    let (status, _) = request_with_handwriting(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body,
    )
    .await;
    assert_eq!(status, 503);
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let id = plan["task"]["id"].as_str().unwrap();
    sqlx::query("UPDATE learning_tasks SET question_type='handwriting_zh_to_en' WHERE id=$1")
        .bind(Uuid::parse_str(id).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let detail_path = format!("/api/v1/me/learning-plans/{id}");
    assert_eq!(
        request(&state, &auth, "GET", &detail_path, Value::Null)
            .await
            .0,
        409,
    );
    let detail = request_with_handwriting(&state, &auth, "GET", &detail_path, Value::Null).await;
    assert_eq!(detail.0, 200, "{}", detail.1);
    assert_eq!(detail.1["question_types"], json!(["handwriting_zh_to_en"]));
    let (status, run) = request_with_handwriting(
        &state,
        &auth,
        "POST",
        &format!("{detail_path}/runs"),
        start_body(None),
    )
    .await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["question_type"], "handwriting_zh_to_en");
    let question_path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let (status, page) =
        request_with_handwriting(&state, &auth, "GET", &question_path, Value::Null).await;
    assert_eq!(status, 200, "{page}");
    let q = &page["items"][0];
    let ink_path = format!("{question_path}/{}/handwriting", q["id"].as_str().unwrap());
    let ink = json!({"strokes":[[{"x":10,"y":10,"t":0},{"x":15,"y":25,"t":42}]]});
    let (_, other) = crate::account_deletion_support::setup_bound(&pool).await;
    assert_eq!(
        request_with_handwriting(&state, &other, "POST", &ink_path, ink.clone())
            .await
            .0,
        404
    );
    assert_eq!(
        request_with_handwriting(&state, &auth, "POST", &ink_path, ink.clone())
            .await
            .0,
        503
    );
    let (status, saved) = request_with_handwriting(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(q, "apple"),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["is_correct"], true);
    assert_eq!(
        request_with_handwriting(&state, &auth, "POST", &ink_path, ink)
            .await
            .0,
        409
    );
    let (status, page) =
        request_with_handwriting(&state, &auth, "GET", &question_path, Value::Null).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["items"][0]["feedback"]["submitted_answer"], "apple");
    sqlx::query("UPDATE learning_questions SET answer_snapshot=answer_snapshot-'normalization_version' WHERE id=$1")
        .bind(q["id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let invalidated = request_with_handwriting(
        &state,
        &auth,
        "POST",
        &ink_path,
        json!({"strokes":[[{"x":10,"y":10,"t":0},{"x":15,"y":25,"t":42}]]}),
    )
    .await;
    assert_eq!(invalidated.0, 409, "{}", invalidated.1);
}

async fn request_with_handwriting(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
) -> (axum::http::StatusCode, Value) {
    request_with_learning_capabilities(state, auth, method, path, body, false).await
}

async fn request_with_learning_capabilities(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
    unified_spelling: bool,
) -> (axum::http::StatusCode, Value) {
    let legacy = "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,handwriting-v1";
    let capabilities = if unified_spelling {
        format!("{legacy},unified-spelling-v1")
    } else {
        legacy.into()
    };
    with_capabilities(state, auth, method, path, body, &capabilities).await
}

async fn with_capabilities(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
    capabilities: &str,
) -> (axum::http::StatusCode, Value) {
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", 0)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header("X-TSZ-Learning-Capabilities", capabilities)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[sqlx::test]
async fn adaptive_wordlist_resumes_only_five_unfinished_words_after_day_change(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let (state, auth, list) = fixture(&pool, 1).await;
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let words = [
        "red", "blue", "green", "white", "brown", "black", "gold", "pink", "orange", "grey", "cat",
        "dog", "tree", "kite", "book", "fox", "owl", "bird", "cup", "sea",
    ];
    for (i, word) in words.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,$4)")
            .bind(list).bind(Uuid::now_v7()).bind(json!({"word":word,"definition":format!("释义{i:02}")})).bind(i as i32).execute(&pool).await.unwrap();
    }
    let path = "/api/v1/me/learning-plans";
    let mut body = preview_body(list, None);
    body["practice_mode"] = json!("adaptive_v1");
    let (status, preview) = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        body.clone(),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["eligible_count"], 20);
    body["name"] = json!("词表直练");
    body["reuse_active"] = json!(true);
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    let (status, plan) = request(&state, &auth, "POST", path, body.clone()).await;
    assert_eq!(status, 200, "{plan}");
    let (status, run) = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        start_body(None),
    )
    .await;
    assert_eq!(status, 200, "{run}");
    let questions_path = format!(
        "/api/v1/me/learning-runs/{}/questions?page_size=50",
        run["id"].as_str().unwrap()
    );
    for round in 1..=3 {
        let (status, page) = request(&state, &auth, "GET", &questions_path, Value::Null).await;
        assert_eq!(status, 200, "{page}");
        let pending: Vec<_> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|q| q["answered"] == false)
            .collect();
        assert_eq!(pending.len(), if round == 3 { 5 } else { 20 });
        let mut seen = std::collections::HashSet::new();
        for q in pending {
            let i: usize = q["prompt"]["definition"]
                .as_str()
                .unwrap()
                .trim_start_matches("释义")
                .parse()
                .unwrap();
            assert!(seen.insert(i));
            if round == 3 {
                assert!(i >= 15);
            }
            let answer = answer_body(
                q,
                if round == 1 && i >= 15 {
                    "wrong"
                } else {
                    words[i]
                },
            );
            let (status, receipt) =
                request(&state, &auth, "POST", &answer_path(&run), answer.clone()).await;
            assert_eq!(status, 200, "{receipt}");
            if round == 1 {
                assert!(receipt["question"]["feedback"].is_null());
            }
            if round == 2 && seen.len() == 20 {
                let (_, replay) = request(&state, &auth, "POST", &answer_path(&run), answer).await;
                assert_eq!(receipt["answer_id"], replay["answer_id"]);
                assert_eq!(replay["run"]["target_count"], 45);
            }
        }
        if round == 2 {
            sqlx::query("UPDATE plan_clock.instant SET at=at+interval '1 day'")
                .execute(&pool)
                .await
                .unwrap();
            let mut resume_input = preview_body(list, None);
            resume_input["practice_mode"] = json!("adaptive_v1");
            let (status, shown) = request(
                &state,
                &auth,
                "POST",
                &format!("{path}/preview"),
                resume_input,
            )
            .await;
            assert_eq!(status, 200, "{shown}");
            assert_eq!(shown["adaptive"]["remaining"], 5);
            assert_eq!(shown["adaptive"]["round_size"], 5);
            body["preview_fingerprint"] = shown["preview_fingerprint"].clone();
            body["idempotency_key"] = json!(Uuid::now_v7());
            let (status, reopened) = request(&state, &auth, "POST", path, body.clone()).await;
            assert_eq!(status, 200, "{reopened}");
            assert_eq!(reopened["current_run"]["id"], run["id"]);
            assert_eq!(reopened["current_run"]["adaptive"]["independent"], 15);
            assert_eq!(reopened["current_run"]["adaptive"]["remaining"], 5);
            assert_eq!(reopened["current_cycle"]["remaining_count"], 5);
        }
    }
    let (_, done) = request(
        &state,
        &auth,
        "GET",
        &format!("{path}/{}", plan["task"]["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(done["current_run"]["state"], "completed", "{done}");
    assert_eq!(done["current_run"]["adaptive"]["corrected"], 5);
    assert_eq!(done["current_run"]["adaptive"]["remaining"], 0);
    assert_eq!(done["current_cycle"]["state"], "completed");

    // A lost response still points at the saved run. An old Continue button on a
    // second device must not open a new practice after this one has finished.
    let (status, replay) = request(&state, &auth, "POST", path, body.clone()).await;
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["current_run"]["id"], run["id"]);
    assert_eq!(replay["current_run"]["state"], "completed");
    body["idempotency_key"] = json!(Uuid::now_v7());
    let (status, stale) = request(&state, &auth, "POST", path, body.clone()).await;
    assert_eq!(
        status, 409,
        "stale continuation returned {}",
        stale["task"]["id"]
    );
    let mut fresh_input = preview_body(list, None);
    fresh_input["practice_mode"] = json!("adaptive_v1");
    let (status, fresh) = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        fresh_input,
    )
    .await;
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(fresh["previous_practice"]["run_id"], run["id"]);
    assert!(fresh.get("adaptive").is_none());
    body["preview_fingerprint"] = fresh["preview_fingerprint"].clone();
    let (status, again) = request(&state, &auth, "POST", path, body).await;
    assert_eq!(status, 200, "{again}");
    assert_ne!(again["task"]["id"], plan["task"]["id"]);
}

#[sqlx::test]
async fn adaptive_wordlist_excludes_changed_custom_words_from_weak_practice(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let item = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,0)",
    )
    .bind(list)
    .bind(item)
    .bind(json!({"word":"cat","definition":"猫"}))
    .execute(&pool)
    .await
    .unwrap();
    let path = "/api/v1/me/learning-plans";
    let mut input = preview_body(list, None);
    input["practice_mode"] = json!("adaptive_v1");
    let (_, p) = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        input.clone(),
    )
    .await;
    let mut body = input.clone();
    body["name"] = json!("薄弱词重练");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p["preview_fingerprint"].clone();
    body["reuse_active"] = json!(true);
    let (status, plan) = request(&state, &auth, "POST", path, body).await;
    assert_eq!(status, 200, "{plan}");
    let (status, run) = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        start_body(None),
    )
    .await;
    assert_eq!(status, 200, "{run}");
    let questions = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    for i in 0..4 {
        let (_, page) = request(&state, &auth, "GET", &questions, Value::Null).await;
        let (status, receipt) = request(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&page["items"][i], "wrong"),
        )
        .await;
        assert_eq!(status, 200, "{receipt}");
    }
    input["weak_from_run_id"] = run["id"].clone();
    for (word, meaning, expected) in [("cat", "猫", 1), ("cat", "小猫", 0), ("dog", "狗", 0)] {
        sqlx::query("UPDATE wordlist_items SET custom_word=$3 WHERE wordlist_id=$1 AND item_id=$2")
            .bind(list)
            .bind(item)
            .bind(json!({"word":word,"definition":meaning}))
            .execute(&pool)
            .await
            .unwrap();
        let (status, preview) = request(
            &state,
            &auth,
            "POST",
            &format!("{path}/preview"),
            input.clone(),
        )
        .await;
        assert_eq!(status, 200, "{preview}");
        assert_eq!(preview["eligible_count"], expected, "{word} {meaning}");
    }
}

#[sqlx::test]
async fn study_board_custom_mastery_rechecks_each_cycle_snapshot(pool: PgPool) {
    let (state, auth, _) = fixture(&pool, 1).await;
    let (status, saved) = call(
        &state, &auth, "POST", "/api/v1/me/wordlists",
        json!({"idempotency_key":Uuid::now_v7(),"name":"自定义词","items":[{
            "item_id":Uuid::now_v7(),"custom_word":{"word":"starlight","definition":"星光"},"private_note":""
        }]}),
    ).await;
    assert_eq!(status, 200, "{saved}");
    let list: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    let mut plans = Vec::new();
    for definition in ["星光", "星辉"] {
        sqlx::query("UPDATE wordlist_items SET custom_word=$2 WHERE wordlist_id=$1")
            .bind(list)
            .bind(json!({"word":"starlight","definition":definition}))
            .execute(&pool)
            .await
            .unwrap();
        let mut body = preview_body(list, Some(1));
        body["practice_mode"] = json!("mastery_v1");
        let (status, preview) = request(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-plans/preview",
            body.clone(),
        )
        .await;
        assert_eq!(status, 200, "{preview}");
        body["name"] = json!(definition);
        body["idempotency_key"] = json!(Uuid::now_v7());
        body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
        let (status, plan) =
            request(&state, &auth, "POST", "/api/v1/me/learning-plans", body).await;
        assert_eq!(status, 200, "{plan}");
        plans.push(plan["task"]["id"].clone());
    }
    let (status, page) = request(&state, &auth, "GET", "/api/v1/me/study-tasks", Value::Null).await;
    assert_eq!(status, 200, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let old = items.iter().find(|item| item["id"] == plans[0]).unwrap();
    assert_eq!(old["blocked"], true);
    assert_eq!(old["action"], "unavailable");
    let (status, home) = request(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-overview",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{home}");
    assert_eq!(home["featured"]["id"], plans[1]);
    assert_eq!(home["featured"]["action"], "start");
    assert_eq!(home["featured"]["total"], 1);
    assert_eq!(home["upcoming_total"], 0);
}

#[sqlx::test]
async fn start_page_opt_in_and_replay_follow_question_visibility(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let (plan, _) = create_plan(&state, &auth, list, Some(2)).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let body = start_body(None);
    let caps = "choice-v1, start-page-v1";
    let mut id = Value::Null;
    for answered in 0..=1 {
        let (status, run) =
            with_capabilities(&state, &auth, "POST", &path, body.clone(), caps).await;
        assert_eq!(status, 200, "{run}");
        let get = format!(
            "/api/v1/me/learning-runs/{}/questions?page=1&page_size=50",
            run["id"].as_str().unwrap()
        );
        let (status, page) = with_capabilities(&state, &auth, "GET", &get, Value::Null, caps).await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(run["initial_questions"], page);
        assert!(page.get("current_run").is_none());
        let (status, mut combined) = with_capabilities(
            &state,
            &auth,
            "GET",
            &get,
            Value::Null,
            "choice-v1,run-page-v1",
        )
        .await;
        assert_eq!(status, 200, "{combined}");
        let mut current = combined
            .as_object_mut()
            .unwrap()
            .remove("current_run")
            .expect("opted-in page includes current run");
        assert_eq!(combined, page);
        let mut expected = run.clone();
        expected
            .as_object_mut()
            .unwrap()
            .remove("initial_questions");
        for view in [&mut expected, &mut current] {
            assert!(
                view.as_object_mut()
                    .unwrap()
                    .remove("server_time")
                    .is_some()
            );
        }
        assert_eq!(current, expected);
        assert_eq!(run["answered_count"], answered);
        if answered == 0 {
            id = run["id"].clone();
            answer_n(&state, &auth, &run, 1).await;
        } else {
            assert_eq!(id, run["id"]);
        }
    }
    sqlx::query(
        "UPDATE wordlist_items SET learning_membership_id=gen_random_uuid() WHERE wordlist_id=$1",
    )
    .bind(list)
    .execute(&pool)
    .await
    .unwrap();
    let (status, replay) =
        with_capabilities(&state, &auth, "POST", &path, body.clone(), caps).await;
    assert_eq!(status, 200, "{replay}");
    let items = replay["initial_questions"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .all(|q| q["content_available"] == false && q["prompt"].is_null())
    );
    let (status, legacy) = call(&state, &auth, "POST", &path, body).await;
    assert_eq!(status, 200, "{legacy}");
    assert_eq!(id, legacy["id"]);
    assert!(legacy.get("initial_questions").is_none());
}

#[test]
fn start_page_contract_has_strict_flat_fields_and_retry_after() {
    use utoipa::OpenApi;
    let spec = serde_json::to_value(tsz_rust::openapi::ApiDoc::openapi()).unwrap();
    let responses = &spec["paths"]["/api/v1/me/learning-plans/{id}/runs"]["post"]["responses"];
    assert!(responses["429"]["headers"]["Retry-After"].is_object());
    let schemas = &spec["components"]["schemas"];
    let run = &schemas["LearningRun"];
    let page = &schemas["LearningQuestionPageResponse"];
    assert_eq!(page["additionalProperties"], false);
    assert_eq!(
        page["required"],
        schemas["LearningQuestionPage"]["required"]
    );
    assert_eq!(
        page["properties"]["current_run"]["$ref"],
        "#/components/schemas/LearningRun"
    );
    assert!(
        schemas["LearningQuestionPage"]["properties"]
            .get("current_run")
            .is_none()
    );
    let start = &schemas["StartLearningRunResponse"];
    assert_eq!(start["additionalProperties"], false);
    assert_eq!(start["required"], run["required"]);
    for (name, field) in run["properties"].as_object().unwrap() {
        assert_eq!(start["properties"][name], *field);
    }
    assert_eq!(
        start["properties"]["initial_questions"]["$ref"],
        "#/components/schemas/LearningQuestionPage"
    );
}

#[sqlx::test]
async fn daily_cap_counts_distinct_mastery_words_across_migration(pool: PgPool) {
    // The two senses of one word are one mastery goal. A custom item adds
    // another; losing its source must shrink the projected quota again.
    let (state, auth, list) = fixture(&pool, 2).await;
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,1)",
    )
    .bind(list)
    .bind(Uuid::now_v7())
    .bind(json!({"word":"dawn","definition":"黎明"}))
    .execute(&pool)
    .await
    .unwrap();
    let (plan, _) = create_plan(&state, &auth, list, Some(2)).await;
    let task: Uuid = serde_json::from_value(plan["task"]["id"].clone()).unwrap();
    sqlx::query("UPDATE learning_tasks SET generation_policy='mastery_v1' WHERE id=$1")
        .bind(task)
        .execute(&pool)
        .await
        .unwrap();
    for expected in [2, 1] {
        for migration in [
            include_str!("../../migrations/20261220154000_daily_check_in_cap.down.sql"),
            include_str!("../../migrations/20261220154000_daily_check_in_cap.up.sql"),
        ] {
            sqlx::raw_sql(migration).execute(&pool).await.unwrap();
            sqlx::query("SELECT check_in_personal($1,check_in_day(statement_timestamp()))")
                .bind(task)
                .execute(&pool)
                .await
                .unwrap();
            let slots: Vec<(i32, i32)> =
                sqlx::query_as("SELECT answered,total FROM check_in_slots WHERE task_id=$1")
                    .bind(task)
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(slots, [(0, expected)]);
        }
        sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND custom_word IS NOT NULL")
            .bind(list)
            .execute(&pool)
            .await
            .unwrap();
    }
}

async fn four_word_plan(pool: &PgPool, count: i32) -> (AppState, AuthUser, Uuid) {
    use crate::wordlists_support::{create_body, next::published_entry};
    let (state, auth, _) = fixture(pool, 1).await;
    let mut entries = Vec::new();
    for (word, gloss) in [
        ("yellow", "黄色"),
        ("green", "绿色"),
        ("blue", "蓝色"),
        ("red", "红色"),
    ] {
        entries.push(published_entry(pool, word, &[gloss]).await);
    }
    let (status, list) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        create_body(&entries),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let mut input = preview_body(
        serde_json::from_value(list["id"].clone()).unwrap(),
        Some(count),
    );
    input["question_type"] = json!("spelling_zh_to_en");
    input["practice_mode"] = json!("mastery_v1");
    let path = "/api/v1/me/learning-plans";
    let (status, preview) = request(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        input.clone(),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    input["name"] = json!("按调度补足");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let (status, plan) = request(&state, &auth, "POST", path, input).await;
    assert_eq!(status, 200, "{plan}");
    let id: Uuid = serde_json::from_value(plan["task"]["id"].clone()).unwrap();
    (state, auth, id)
}

#[sqlx::test]
async fn first_window_requires_opt_in_and_preserves_full_issue(pool: PgPool) {
    for short in [true, false] {
        let (state, auth, id) = four_word_plan(&pool, 3).await;
        let path = format!("/api/v1/me/learning-plans/{id}/runs");
        let input = start_body(None);
        let base = "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,start-page-v1";
        let caps = if short {
            format!("{base},first-window-v1")
        } else {
            base.to_owned()
        };
        let (status, run) =
            with_capabilities(&state, &auth, "POST", &path, input.clone(), &caps).await;
        assert_eq!(status, 200, "{run}");
        let first = &run["initial_questions"];
        assert_eq!(run["target_count"], 3);
        assert_eq!(first["pagination"]["total"], 3);
        assert_eq!(first["pagination"]["page_size"], if short { 2 } else { 50 });
        let n = if short { 2 } else { 3 };
        assert_eq!(first["items"].as_array().unwrap().len(), n);
        let (status, full) = with_capabilities(&state, &auth, "POST", &path, input, base).await;
        assert_eq!(status, 200, "{full}");
        assert_eq!(run["id"], full["id"]);
        let items = full["initial_questions"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(first["items"].as_array().unwrap(), &items[..n]);
    }
}

#[sqlx::test]
async fn first_mastery_batch_refills_after_a_scheduled_entry_is_withdrawn(pool: PgPool) {
    use crate::wordlists_support::next::set_archived;
    let (state, auth, id) = four_word_plan(&pool, 2).await;
    let path = "/api/v1/me/learning-plans";
    let ordered:Vec<Uuid>=sqlx::query_scalar("SELECT u.entry_id FROM learning_cycle_units u JOIN learning_cycles c ON c.id=u.cycle_id WHERE c.task_id=$1 ORDER BY u.position")
        .bind(id).fetch_all(&pool).await.unwrap();
    assert_eq!(ordered.len(), 4);
    // Both withdrawals force the refill past the scheduler's limit + 1 probe.
    set_archived(&pool, ordered[0], true).await;
    set_archived(&pool, ordered[1], true).await;
    let mut guard = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_question_spelling_hints IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *guard)
        .await
        .unwrap();
    let opened = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        request(
            &state,
            &auth,
            "POST",
            &format!("{path}/{id}/runs"),
            start_body(None),
        ),
    )
    .await;
    guard.rollback().await.unwrap();
    let (status, run) = opened.expect("first spelling run should not wait for historical hints");
    assert_eq!(status, 200, "{run}");
    let issued: Vec<Uuid> = sqlx::query_scalar(
        "SELECT entry_id FROM learning_questions WHERE run_id=$1 ORDER BY position",
    )
    .bind(serde_json::from_value::<Uuid>(run["id"].clone()).unwrap())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(issued, &ordered[2..]);
}
