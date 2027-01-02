mod account_deletion_support;
mod learning_tasks_support;
mod wordlists_support;
use account_deletion_support::call;
use learning_tasks_support::*;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

async fn enroll(pool: &PgPool, user: Uuid) {
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled) VALUES($1,true)")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

#[sqlx::test]
async fn historical_spelling_answer_is_graded_without_creating_memory(pool: PgPool) {
    let (mut state, auth, list) = setup(&pool).await;
    state.learning_memory_enabled = true;
    enroll(&pool, auth.subject).await;
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let original = sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .fetch_one(&pool)
        .await
        .unwrap();
    let legacy = wordlists_support::historical_run_entry(&pool, list, original, "apple").await;
    // Keep all node IDs and answers consistent, as in a genuinely issued legacy question.
    sqlx::query("UPDATE lexicon.entry_publications legacy SET snapshot=legacy.snapshot || jsonb_build_object('forms',p.snapshot->'forms','meanings',p.snapshot->'meanings') FROM learning_source.current_publications p JOIN lexicon.entries e ON e.id=$1 WHERE p.entry_id=$2 AND legacy.id=e.current_publication_id")
        .bind(legacy).bind(original).execute(&pool).await.unwrap();
    let page = questions(&state, &auth, &run).await;
    let (status, answer) = call(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(&page["items"][0], "apple"),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["is_correct"], true);
    let counts: (i64,i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM learning_memories WHERE user_id=$1),(SELECT count(*) FROM learning_memory_sources WHERE user_id=$1),(SELECT count(*) FROM learning_memory_events WHERE user_id=$1)")
        .bind(auth.subject).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (0, 0, 0));
}

#[sqlx::test]
async fn default_disabled_then_cross_wordlist_and_concurrent_replay(pool: PgPool) {
    let (mut state, auth, list) = setup(&pool).await;
    state.learning_memory_enabled = true;
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    let path = answer_path(&run);
    let first = answer_body(&qs["items"][0], "apple");
    assert_eq!(
        call(&state, &auth, "POST", &path, first.clone()).await.0,
        200
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    enroll(&pool, auth.subject).await;
    assert_eq!(call(&state, &auth, "POST", &path, first).await.0, 200);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memory_events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap();
    let other = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    assert_eq!(other.0, 200);
    let other = Uuid::parse_str(other.1["id"].as_str().unwrap()).unwrap();
    let a = create(&state, &auth, list, "longterm").await;
    let b = create(&state, &auth, other, "longterm").await;
    let ra = start(&state, &auth, &a).await;
    let rb = start(&state, &auth, &b).await;
    let qa = questions(&state, &auth, &ra).await;
    let qb = questions(&state, &auth, &rb).await;
    let body = answer_body(&qa["items"][0], "apple");
    let pa = answer_path(&ra);
    let (x, y) = tokio::join!(
        call(&state, &auth, "POST", &pa, body.clone()),
        call(&state, &auth, "POST", &pa, body.clone())
    );
    assert_eq!(x.0, 200, "{}", x.1);
    assert_eq!(y.0, 200, "{}", y.1);
    assert_eq!(x.1["answer_id"], y.1["answer_id"]);
    let before: (Uuid, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("SELECT id,due_at FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&rb),
            answer_body(&qb["items"][0], "apple")
        )
        .await
        .0,
        200
    );
    let after: (Uuid, chrono::DateTime<chrono::Utc>, i16, i64) =
        sqlx::query_as("SELECT id,due_at,interval_step,revision FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after, (before.0, before.1, 0, 2));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memory_sources")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memory_events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &pa,
            answer_body(&qa["items"][0], "wrong")
        )
        .await
        .0,
        409
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_completions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    for table in [
        "learning_memories",
        "learning_memory_sources",
        "learning_memory_events",
        "learning_memory_enrollments",
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table}"
            )))
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }
}

#[sqlx::test]
async fn completion_and_memory_roll_back_together(pool: PgPool) {
    let (mut state, auth, list) = setup(&pool).await;
    state.learning_memory_enabled = true;
    enroll(&pool, auth.subject).await;
    let task = create(&state, &auth, list, "daily").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    let path = answer_path(&run);
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &path,
            answer_body(&qs["items"][0], "wrong")
        )
        .await
        .0,
        200
    );
    sqlx::raw_sql("CREATE FUNCTION fail_memory_event() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture memory failure'; END $$; CREATE TRIGGER fail_memory_event BEFORE INSERT ON learning_memory_events FOR EACH ROW EXECUTE FUNCTION fail_memory_event();").execute(&pool).await.unwrap();
    let last = answer_body(&qs["items"][1], "wrong");
    assert_eq!(
        call(&state, &auth, "POST", &path, last.clone()).await.0,
        500
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_answers")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_completions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    sqlx::raw_sql("DROP TRIGGER fail_memory_event ON learning_memory_events; DROP FUNCTION fail_memory_event();").execute(&pool).await.unwrap();
    let completed = call(&state, &auth, "POST", &path, last).await;
    assert_eq!(completed.0, 200, "{}", completed.1);
    assert_eq!(completed.1["run"]["state"], "completed");
    assert_eq!(completed.1["run"]["correct_count"], 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM learning_memories WHERE stage='relearning'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        2
    );
    let fields = completed
        .1
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        fields,
        [
            "answer_id",
            "question_id",
            "is_correct",
            "accepted_at",
            "phase_completed",
            "phase_summary",
            "next_phase",
            "run",
            "question"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
}

#[sqlx::test]
async fn content_epoch_protects_new_memory_from_old_questions(pool: PgPool) {
    let (mut state, auth, list) = setup(&pool).await;
    state.learning_memory_enabled = true;
    enroll(&pool, auth.subject).await;
    let original = create(&state, &auth, list, "longterm").await;
    let old = start(&state, &auth, &original).await;
    let oq = questions(&state, &auth, &old).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&old),
            answer_body(&oq["items"][0], "apple")
        )
        .await
        .0,
        200
    );
    let another = create(&state, &auth, list, "longterm").await;
    let stale = start(&state, &auth, &another).await;
    let sq = questions(&state, &auth, &stale).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][0]["definitions"][0]["text"] = json!("新的中文释义");
    })
    .await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&stale),
            answer_body(&sq["items"][0], "apple")
        )
        .await
        .0,
        409
    );
    let memory: (i64, String) = sqlx::query_as("SELECT memory_epoch,stage FROM learning_memories")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(memory, (1, "learning".into()));
    let fresh_task = create(&state, &auth, list, "longterm").await;
    let fresh = start(&state, &auth, &fresh_task).await;
    let fq = questions(&state, &auth, &fresh).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&fresh),
            answer_body(&fq["items"][0], "apple")
        )
        .await
        .0,
        200
    );
    let memory: (i64, String, i16) =
        sqlx::query_as("SELECT memory_epoch,stage,interval_step FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(memory, (2, "learning".into(), 0));
}

#[sqlx::test]
async fn migration_empty_roundtrip_and_populated_rollback_guard(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../migrations/20261024040000_learning_memory_due_index.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261024030000_learning_memory_retention.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261024020000_learning_review.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261024010000_learning_memory.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261024010000_learning_memory.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261024020000_learning_review.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261024030000_learning_memory_retention.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261024040000_learning_memory_due_index.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let (_, auth, _) = setup(&pool).await;
    enroll(&pool, auth.subject).await;
    let mut tx = pool.begin().await.unwrap();
    let error = sqlx::raw_sql(include_str!(
        "../migrations/20261024010000_learning_memory.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("personal learning memory data exists")
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memory_enrollments")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

async fn ready_memory(
    pool: &PgPool,
    wrong: bool,
) -> (
    tsz_rust::state::AppState,
    tsz_rust::auth::extract::AuthUser,
    Uuid,
) {
    let (mut state, auth, list) = setup(pool).await;
    state.learning_memory_enabled = true;
    let enabled = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/memory/enrollment",
        json!({"enabled":true}),
    )
    .await;
    assert_eq!(enabled.0, 200, "{}", enabled.1);
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&qs["items"][0], if wrong { "wrong" } else { "apple" })
        )
        .await
        .0,
        200
    );
    sqlx::query("UPDATE learning_memories SET due_at=clock_timestamp()-interval '1 minute',last_feedback_at=clock_timestamp()-interval '11 minutes' WHERE user_id=$1").bind(auth.subject).execute(pool).await.unwrap();
    (state, auth, list)
}
fn review_body(mode: &str) -> Value {
    json!({"idempotency_key":Uuid::now_v7(),"mode":mode,"limit":20})
}
#[sqlx::test]
async fn review_due_answer_is_idempotent_and_never_completes_or_rewards(pool: PgPool) {
    let (state, auth, _) = ready_memory(&pool, false).await;
    let overview = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/memory/overview",
        Value::Null,
    )
    .await;
    assert_eq!(overview.0, 200, "{}", overview.1);
    assert_eq!(overview.1["due_count"], 1);
    let body = review_body("due");
    let session = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        body.clone(),
    )
    .await;
    assert_eq!(session.0, 200, "{}", session.1);
    let replay = call(&state, &auth, "POST", "/api/v1/me/review-sessions", body).await;
    assert_eq!(replay.1["id"], session.1["id"]);
    assert!(session.1["items"][0]["feedback"].is_null());
    assert!(session.1["items"][0]["revealed_answers"].is_null());
    let path = format!(
        "/api/v1/me/review-sessions/{}/answers",
        session.1["id"].as_str().unwrap()
    );
    let answer = json!({"idempotency_key":Uuid::now_v7(),"item_id":session.1["items"][0]["id"],"answer":"apple"});
    let (a, b) = tokio::join!(
        call(&state, &auth, "POST", &path, answer.clone()),
        call(&state, &auth, "POST", &path, answer)
    );
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(b.0, 200, "{}", b.1);
    assert_eq!(a.1["answer_id"], b.1["answer_id"]);
    assert_eq!(a.1["memory_effect"], "review_passed");
    assert_eq!(a.1["session"]["state"], "completed");
    assert_eq!(
        sqlx::query_scalar::<_, i16>("SELECT interval_step FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_completions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_reward_settlements")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_review_attempts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}
#[sqlx::test]
async fn retest_budget_shared_between_sessions_and_hint_does_not_promote(pool: PgPool) {
    let (state, auth, _) = ready_memory(&pool, true).await;
    let a = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("retest"),
    )
    .await;
    assert_eq!(a.0, 200, "{}", a.1);
    let b = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("retest"),
    )
    .await;
    assert_eq!(a.1["id"], b.1["id"]);
    assert_eq!(
        sqlx::query_scalar::<_, i16>("SELECT retest_issued FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    let id = a.1["id"].as_str().unwrap();
    let item = a.1["items"][0]["id"].as_str().unwrap();
    let reveal = call(
        &state,
        &auth,
        "POST",
        &format!("/api/v1/me/review-sessions/{id}/items/{item}/reveal"),
        json!({}),
    )
    .await;
    assert_eq!(reveal.0, 200, "{}", reveal.1);
    assert!(reveal.1["items"][0]["revealed_answers"].is_array());
    let answer = call(
        &state,
        &auth,
        "POST",
        &format!("/api/v1/me/review-sessions/{id}/answers"),
        json!({"idempotency_key":Uuid::now_v7(),"item_id":item,"answer":"apple"}),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    assert_eq!(answer.1["memory_effect"], "practice_assisted");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT stage FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "relearning"
    );
    sqlx::query(
        "UPDATE learning_memories SET last_feedback_at=clock_timestamp()-interval '11 minutes'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let second = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("retest"),
    )
    .await;
    assert_eq!(second.0, 200, "{}", second.1);
    let result=call(&state,&auth,"POST",&format!("/api/v1/me/review-sessions/{}/answers",second.1["id"].as_str().unwrap()),json!({"idempotency_key":Uuid::now_v7(),"item_id":second.1["items"][0]["id"],"answer":"wrong"})).await;
    assert_eq!(result.0, 200, "{}", result.1);
    sqlx::query(
        "UPDATE learning_memories SET last_feedback_at=clock_timestamp()-interval '11 minutes'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            "/api/v1/me/review-sessions",
            review_body("retest")
        )
        .await
        .0,
        409
    );
    assert_eq!(
        sqlx::query_scalar::<_, i16>("SELECT retest_issued FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
}
#[sqlx::test]
async fn revoked_review_hides_snapshots_and_rejects_answers(pool: PgPool) {
    let (state, auth, list) = ready_memory(&pool, false).await;
    let s = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(s.0, 200, "{}", s.1);
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::set_archived(&pool, entry, true).await;
    let path = format!("/api/v1/me/review-sessions/{}", s.1["id"].as_str().unwrap());
    let hidden = call(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(hidden.0, 200);
    assert!(hidden.1["items"][0]["prompt"].is_null());
    assert_eq!(call(&state,&auth,"POST",&format!("{path}/answers"),json!({"idempotency_key":Uuid::now_v7(),"item_id":s.1["items"][0]["id"],"answer":"apple"})).await.0,409);
    let page = call(&state, &auth, "GET", "/api/v1/me/memory/items", Value::Null).await;
    assert_eq!(page.0, 200, "{}", page.1);
    assert!(page.1["items"][0]["label"].is_null());
    let (_, other) = account_deletion_support::setup_bound(&pool).await;
    assert_eq!(call(&state, &other, "GET", &path, Value::Null).await.0, 409);
}

#[sqlx::test]
async fn normal_review_stale_evidence_and_paused_memory_are_not_overwritten(pool: PgPool) {
    let (state, auth, list) = ready_memory(&pool, false).await;
    let s = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(s.0, 200, "{}", s.1);
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&qs["items"][0], "apple")
        )
        .await
        .0,
        200
    );
    let resumed = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(resumed.0, 200, "{}", resumed.1);
    assert_eq!(resumed.1["id"], s.1["id"]);
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM learning_memories")
        .fetch_one(&pool)
        .await
        .unwrap();
    let old = call(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/review-sessions/{}/answers",
            s.1["id"].as_str().unwrap()
        ),
        json!({"idempotency_key":Uuid::now_v7(),"item_id":s.1["items"][0]["id"],"answer":"wrong"}),
    )
    .await;
    assert_eq!(old.0, 200, "{}", old.1);
    assert_eq!(old.1["memory_effect"], "practice_only_stale");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT revision FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        revision
    );
    let page = call(&state, &auth, "GET", "/api/v1/me/memory/items", Value::Null).await;
    let m = &page.1["items"][0];
    let pause = format!("/api/v1/me/memory/items/{}", m["id"].as_str().unwrap());
    assert_eq!(
        call(
            &state,
            &auth,
            "PATCH",
            &pause,
            json!({"paused":true,"expected_revision":m["revision"]})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(
            &state,
            &auth,
            "PATCH",
            &pause,
            json!({"paused":false,"expected_revision":m["revision"]})
        )
        .await
        .0,
        409
    );
    assert_eq!(
        call(
            &state,
            &auth,
            "GET",
            "/api/v1/me/memory/overview",
            Value::Null
        )
        .await
        .1["paused_count"],
        1
    );
}

#[sqlx::test]
async fn retest_crosses_four_am_by_expiring_not_spending_the_new_day(pool: PgPool) {
    let (mut state, auth, _) = ready_memory(&pool, true).await;
    sqlx::raw_sql("CREATE SCHEMA memory_clock; CREATE TABLE memory_clock.instant(at timestamptz); INSERT INTO memory_clock.instant VALUES('2030-01-01T19:59:00Z'); CREATE FUNCTION memory_clock.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE AS 'SELECT at FROM memory_clock.instant';").execute(&pool).await.unwrap();
    let timed = sqlx::postgres::PgPoolOptions::new()
        .max_connections(3)
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO memory_clock,public,pg_catalog")
                    .execute(c)
                    .await?;
                Ok(())
            })
        })
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    state.pool = timed.clone();
    let s = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("retest"),
    )
    .await;
    assert_eq!(s.0, 200, "{}", s.1);
    assert_eq!(s.1["items"][0]["expires_at"], "2030-01-01T20:00:00Z");
    sqlx::query("UPDATE memory_clock.instant SET at='2030-01-01T20:01:00Z'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(call(&state,&auth,"POST",&format!("/api/v1/me/review-sessions/{}/answers",s.1["id"].as_str().unwrap()),json!({"idempotency_key":Uuid::now_v7(),"item_id":s.1["items"][0]["id"],"answer":"apple"})).await.0,409);
    let next = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("retest"),
    )
    .await;
    assert_eq!(next.0, 200, "{}", next.1);
    assert_ne!(next.1["id"], s.1["id"]);
    assert_eq!(
        sqlx::query_scalar::<_, i16>("SELECT retest_issued FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    timed.close().await;
}

#[sqlx::test]
async fn feature_gate_preserves_legacy_answers_without_memory_writes(pool: PgPool) {
    let (mut state, auth, list) = ready_memory(&pool, false).await;
    state.learning_memory_enabled = false;
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_memory_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&qs["items"][0], "wrong")
        )
        .await
        .0,
        200
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memory_events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        before
    );
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            "/api/v1/me/review-sessions",
            review_body("due")
        )
        .await
        .0,
        404
    );
    assert_eq!(
        call(
            &state,
            &auth,
            "GET",
            "/api/v1/me/memory/overview",
            Value::Null
        )
        .await
        .1["available"],
        false
    );
}

#[sqlx::test]
async fn current_profile_start_and_stale_retest_reveal_are_guarded(pool: PgPool) {
    let (state, auth, list) = ready_memory(&pool, true).await;
    let first = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("retest"),
    )
    .await;
    assert_eq!(first.0, 200, "{}", first.1);
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&qs["items"][0], "apple")
        )
        .await
        .0,
        200
    );
    let overview = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/memory/overview",
        Value::Null,
    )
    .await;
    assert!(overview.1["current_session_id"].is_null(), "{}", overview.1);
    let reveal = format!(
        "/api/v1/me/review-sessions/{}/items/{}/reveal",
        first.1["id"].as_str().unwrap(),
        first.1["items"][0]["id"].as_str().unwrap()
    );
    assert_eq!(call(&state, &auth, "POST", &reveal, json!({})).await.0, 409);
    sqlx::query("UPDATE student_profiles SET english_variant='AmE' WHERE user_id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let switched = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(switched.0, 409, "{}", switched.1);
}

#[sqlx::test]
async fn stale_answer_feedback_starts_a_fresh_cooldown(pool: PgPool) {
    let (state, auth, list) = ready_memory(&pool, false).await;
    let old = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(old.0, 200, "{}", old.1);
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&qs["items"][0], "wrong")
        )
        .await
        .0,
        200
    );
    sqlx::query("UPDATE learning_memories SET last_feedback_at=clock_timestamp()-interval '11 minutes',due_at=clock_timestamp()-interval '1 minute'").execute(&pool).await.unwrap();
    let stale=call(&state,&auth,"POST",&format!("/api/v1/me/review-sessions/{}/answers",old.1["id"].as_str().unwrap()),json!({"idempotency_key":Uuid::now_v7(),"item_id":old.1["items"][0]["id"],"answer":"wrong"})).await;
    assert_eq!(stale.0, 200, "{}", stale.1);
    assert_eq!(stale.1["memory_effect"], "practice_only_stale");
    let next = create(&state, &auth, list, "longterm").await;
    let nr = start(&state, &auth, &next).await;
    let nq = questions(&state, &auth, &nr).await;
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            &answer_path(&nr),
            answer_body(&nq["items"][0], "apple")
        )
        .await
        .0,
        200
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT stage FROM learning_memories")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "relearning"
    );
    let accepted: chrono::DateTime<chrono::Utc> =
        stale.1["accepted_at"].as_str().unwrap().parse().unwrap();
    let due: chrono::DateTime<chrono::Utc> =
        stale.1["next_due_at"].as_str().unwrap().parse().unwrap();
    assert!(due >= accepted + chrono::Duration::minutes(10));
}

#[sqlx::test]
async fn due_listing_and_pause_respect_source_budget_and_publication_checks(pool: PgPool) {
    let (state, auth, list) = ready_memory(&pool, true).await;
    sqlx::query("UPDATE learning_memories SET retest_day=((clock_timestamp() AT TIME ZONE 'Asia/Shanghai')-interval '4 hours')::date,retest_issued=2").execute(&pool).await.unwrap();
    let page = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/memory/items?filter=due",
        Value::Null,
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.1);
    assert!(page.1["items"].as_array().unwrap().is_empty());
    let (id,revision):(Uuid,i64)=sqlx::query_as("UPDATE learning_memories SET content_available=false,checked_publication_id=(SELECT publication_id FROM learning_source.current_publications p WHERE p.entry_id=learning_memories.entry_id),checked_cefr_level='A1',retest_issued=0 RETURNING id,revision").fetch_one(&pool).await.unwrap();
    let paused = call(
        &state,
        &auth,
        "PATCH",
        &format!("/api/v1/me/memory/items/{id}"),
        json!({"paused":false,"expected_revision":revision}),
    )
    .await;
    assert_eq!(paused.0, 200, "{}", paused.1);
    assert_eq!(paused.1["content_available"], false);
    sqlx::query("UPDATE learning_memories SET checked_publication_id=gen_random_uuid()")
        .execute(&pool)
        .await
        .unwrap();
    let refreshed = call(&state, &auth, "GET", "/api/v1/me/memory/items", Value::Null).await;
    assert_eq!(refreshed.0, 200, "{}", refreshed.1);
    assert_eq!(refreshed.1["items"][0]["content_available"], true);
    sqlx::query("DELETE FROM wordlists WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let hidden = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/memory/items?filter=due",
        Value::Null,
    )
    .await;
    assert_eq!(hidden.0, 200, "{}", hidden.1);
    assert!(hidden.1["items"].as_array().unwrap().is_empty());
}

#[sqlx::test]
async fn content_reset_does_not_reissue_retest_or_spend_its_budget(pool: PgPool) {
    let (state, auth, list) = ready_memory(&pool, true).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][0]["definitions"][0]["text"] = json!("更新后的独立中文释义");
    })
    .await;
    // The old observation no longer grants access after the new publication was reviewed.
    let stale = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(stale.0, 409, "{}", stale.1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_review_items WHERE user_id=$1")
            .bind(auth.subject)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let task = create(&state, &auth, list, "longterm").await;
    let run = start(&state, &auth, &task).await;
    let qs = questions(&state, &auth, &run).await;
    let fresh = call(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(&qs["items"][0], "apple"),
    )
    .await;
    assert_eq!(fresh.0, 200, "{}", fresh.1);
    let (epoch, issued): (i64, i16) =
        sqlx::query_as("SELECT memory_epoch,retest_issued FROM learning_memories WHERE user_id=$1")
            .bind(auth.subject)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((epoch, issued), (2, 0));
}

#[sqlx::test]
async fn review_start_skips_unchanged_memory_writes(pool: PgPool) {
    let (state, auth, _) = ready_memory(&pool, false).await;
    // A prior scan has already validated this publication and level. Issuing a
    // normal review should only create session data, without a new row version.
    let before: String = sqlx::query_scalar(
        "UPDATE learning_memories m SET checked_cefr_level='A1',
         checked_publication_id=(SELECT publication_id FROM learning_source.current_publications p WHERE p.entry_id=m.entry_id)
         WHERE user_id=$1 RETURNING xmin::text",
    ).bind(auth.subject).fetch_one(&pool).await.unwrap();
    let session = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(session.0, 200, "{}", session.1);
    assert_eq!(session.1["target_count"], 1);
    let after: String =
        sqlx::query_scalar("SELECT xmin::text FROM learning_memories WHERE user_id=$1")
            .bind(auth.subject)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after, before);
}

#[sqlx::test]
async fn pause_and_resume_return_the_same_effective_due_time_as_listing(pool: PgPool) {
    let (state, auth, _) = ready_memory(&pool, true).await;
    // A failed retest preserves the original due time but restarts the cooldown.
    sqlx::query("UPDATE learning_memories SET last_feedback_at=clock_timestamp() WHERE user_id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    for paused in [true, false] {
        let page = call(&state, &auth, "GET", "/api/v1/me/memory/items", Value::Null).await;
        assert_eq!(page.0, 200, "{}", page.1);
        let item = &page.1["items"][0];
        let response = call(
            &state,
            &auth,
            "PATCH",
            &format!("/api/v1/me/memory/items/{}", item["id"].as_str().unwrap()),
            json!({"paused":paused,"expected_revision":item["revision"]}),
        )
        .await;
        assert_eq!(response.0, 200, "{}", response.1);
        assert_eq!(response.1["paused"], paused);
        assert_eq!(response.1["due_at"], item["due_at"]);
    }
}

#[sqlx::test]
async fn review_scan_resets_changed_signature_before_issuing_snapshot(pool: PgPool) {
    let (state, auth, _) = ready_memory(&pool, true).await;
    let (epoch, revision, signature): (i64, i64, Vec<u8>) = sqlx::query_as(
        "SELECT memory_epoch,revision,content_signature FROM learning_memories WHERE user_id=$1",
    )
    .bind(auth.subject)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE learning_memories SET content_signature=decode(repeat('00',32),'hex') WHERE user_id=$1")
        .bind(auth.subject).execute(&pool).await.unwrap();
    let session = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/review-sessions",
        review_body("due"),
    )
    .await;
    assert_eq!(session.0, 200, "{}", session.1);
    assert_eq!(session.1["items"][0]["kind"], "due");
    let reset: bool = sqlx::query_scalar(
        "SELECT m.memory_epoch=$2 AND m.revision=$3 AND m.content_signature=$4
            AND m.stage='unverified' AND m.last_feedback_at IS NULL AND m.retest_issued=0
            AND i.memory_epoch=m.memory_epoch AND i.memory_revision=m.revision
            AND i.content_signature=m.content_signature
         FROM learning_memories m JOIN learning_review_items i ON i.memory_id=m.id
         WHERE m.user_id=$1",
    )
    .bind(auth.subject)
    .bind(epoch + 1)
    .bind(revision + 1)
    .bind(signature)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(reset);
}

#[sqlx::test]
async fn memory_lists_allow_concurrent_account_reads(pool: PgPool) {
    let (mut state, auth, _) = setup(&pool).await;
    state.learning_memory_enabled = true;
    enroll(&pool, auth.subject).await;
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR SHARE")
        .bind(auth.subject)
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    for path in ["/api/v1/me/memory/overview", "/api/v1/me/memory/items"] {
        let (status, page) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            call(&state, &auth, "GET", path, Value::Null),
        )
        .await
        .expect("memory read blocked by another reader");
        assert_eq!(status, 200, "{page}");
    }
    reader.rollback().await.unwrap();
}
