use super::*;

#[sqlx::test]
async fn opened_spelling_hint_does_not_count_as_independent_recall(pool: PgPool) {
    let mut f = fixture(&pool).await;
    // Publish a formal audio reference without storing the file. The matching IPA remains usable.
    publish_test_read_aloud_demo(&pool, f.entries[0]).await;
    f.state.learning_memory_enabled = true;
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled) VALUES($1,true)")
        .bind(f.auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    for assisted in [true, false] {
        let mut input = json!({"question_type":"form_spelling_zh_to_en","practice_mode":"mastery_v1",
            "task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
        let preview = structured_request(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            input.clone(),
        )
        .await;
        input["idempotency_key"] = json!(Uuid::now_v7());
        input["name"] = json!("原形拼写");
        input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
        let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", input).await;
        let run = structured_request(
            &f,
            "POST",
            &format!(
                "/api/v1/me/learning-plans/{}/runs",
                plan["task"]["id"].as_str().unwrap()
            ),
            learning_tasks_support::start_body(None),
        )
        .await;
        let qs = structured_request(
            &f,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        let question = &qs["items"][0];
        assert_eq!(question["form_spelling"], true);
        assert!(question.get("phonetic").is_none());
        assert!(question["feedback"].is_null());
        if assisted {
            let hint = structured_request(
                &f,
                "GET",
                &format!(
                    "/api/v1/me/learning-runs/{}/questions/{}/audio?accent=uk",
                    run["id"].as_str().unwrap(),
                    question["id"].as_str().unwrap()
                ),
                Value::Null,
            )
            .await;
            assert!(
                hint["phonetic"].as_str().is_some_and(|ipa| !ipa.is_empty()),
                "{hint}"
            );
            assert!(hint["audio"].is_null());
        }
        let receipt = structured_request(
            &f,
            "POST",
            &learning_tasks_support::answer_path(&run),
            learning_tasks_support::answer_body(question, "apple"),
        )
        .await;
        assert_eq!(receipt["is_correct"], true, "{receipt}");
        let (opened, days, events): (bool,i16,i64) = sqlx::query_as(
            "SELECT EXISTS(SELECT FROM learning_question_spelling_hints h WHERE h.question_id=q.id), u.practice_success_days,
             (SELECT count(*) FROM learning_memory_events e WHERE e.answer_id=u.covered_answer_id)
             FROM learning_questions q JOIN learning_cycle_units u ON q.cycle_unit_id=u.id WHERE q.id=$1")
            .bind(question["id"].as_str().unwrap().parse::<Uuid>().unwrap()).fetch_one(&pool).await.unwrap();
        assert_eq!(
            (opened, days, events),
            (assisted, i16::from(!assisted), i64::from(!assisted))
        );
    }
}

#[sqlx::test]
async fn structured_direct_spelling_resumes_a_matching_legacy_run(pool: PgPool) {
    let f = fixture(&pool).await;
    let mut legacy = json!({
        "task_type":"longterm","wordlist_ids":[f.list],"practice_mode":"mastery_v1",
        "daily_question_count":null,"schedule":null
    });
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        legacy.clone(),
    )
    .await;
    legacy["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    legacy["reuse_active"] = json!(true);
    legacy["idempotency_key"] = json!(Uuid::now_v7());
    legacy["name"] = json!("旧词表直练");
    let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", legacy).await;
    let id = plan["task"]["id"].as_str().unwrap();
    let path = format!("/api/v1/me/learning-plans/{id}/runs");
    let run = structured_request(&f, "POST", &path, learning_tasks_support::start_body(None)).await;

    let mut upgraded = json!({
        "task_type":"longterm","wordlist_ids":[f.list],"practice_mode":"mastery_v1",
        "daily_question_count":null,"schedule":null,"reuse_active":true,
        "question_type":"form_spelling_zh_to_en"
    });
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        upgraded.clone(),
    )
    .await;
    assert_eq!(preview["can_create"], true, "{preview}");
    upgraded["name"] = json!("新版词表直练");
    upgraded["idempotency_key"] = json!(Uuid::now_v7());
    upgraded["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let resumed =
        structured_request(&f, "POST", "/api/v1/me/learning-plans", upgraded.clone()).await;
    assert_eq!(resumed["task"]["id"], id);
    assert_eq!(resumed["current_run"]["id"], run["id"]);
    assert_eq!(
        structured_request(&f, "POST", "/api/v1/me/learning-plans", upgraded).await["current_run"]
            ["id"],
        run["id"]
    );
}

#[sqlx::test]
async fn mastery_cards_skip_single_choice_search_when_spelling_covers_withdrawn_options(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let mut input = json!({
        "task_type":"longterm","wordlist_ids":[list],"practice_mode":"mastery_v1",
        "daily_question_count":null,"schedule":null,"question_type":"multi_select_en_to_zh",
        "choice_policy":"multi_single_spelling_v1"
    });
    let path = "/api/v1/me/learning-plans";
    let preview = structured_request(&f, "POST", &format!("{path}/preview"), input.clone()).await;
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("多选替代");
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(&f, "POST", path, input).await;
    let polo: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::set_archived(&pool, polo, true).await;
    let mut gate = pool.begin().await.unwrap();
    // Only single-choice recall needs this index. Both targets still have
    // independently usable spelling clues after the distractor is withdrawn.
    sqlx::query("LOCK TABLE lexicon.question_candidate_index IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        structured_request(&f, "GET", path, Value::Null),
    )
    .await;
    gate.rollback().await.unwrap();
    let page = result.expect("checking availability must not redraw unrelated options");
    let card = &page["items"][0];
    assert_eq!(card["task"]["id"], plan["task"]["id"]);
    assert_eq!(card["current_cycle"]["available_remaining_count"], 2);
    assert_eq!(card["today_available_count"], 2);
    assert_eq!(card["can_start"], true);
}

#[sqlx::test]
async fn structured_coverage_replaces_the_active_batch_after_a_distractor_is_withdrawn(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let mut input = json!({
        "task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null,
        "question_type":"multi_select_en_to_zh","choice_policy":"mixed_tiered_v1"
    });
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("覆盖多选");
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", input).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let run = structured_request(&f, "POST", &path, learning_tasks_support::start_body(None)).await;
    let old_id = run["id"].as_str().unwrap();
    let polo: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::set_archived(&pool, polo, true).await;
    let withdrawn = structured_request(
        &f,
        "GET",
        &format!("/api/v1/me/learning-runs/{old_id}"),
        Value::Null,
    )
    .await;
    assert_eq!(withdrawn["state"], "invalidated");
    let replacement = structured_request(
        &f,
        "POST",
        &path,
        learning_tasks_support::start_body(Some(old_id)),
    )
    .await;
    assert_ne!(replacement["id"], run["id"]);
    let replacement_id = replacement["id"].as_str().unwrap();
    let items = structured_request(
        &f,
        "GET",
        &format!("/api/v1/me/learning-runs/{replacement_id}/questions"),
        Value::Null,
    )
    .await;
    assert_eq!(items["items"][0]["form_spelling"], true);
    assert!(items["items"][0]["multi_select"].is_null());
    let mut tx = pool.begin().await.unwrap();
    let rollback = sqlx::raw_sql(include_str!(
        "../../migrations/20261206150500_structured_gloss_recall.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap_err();
    tx.rollback().await.unwrap();
    assert!(
        rollback
            .to_string()
            .contains("cannot roll back structured practice")
    );
}

#[sqlx::test]
async fn withdrawn_multi_options_preserve_single_fallback_and_unaffected_targets(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let list_id: Uuid = serde_json::from_value(list.clone()).unwrap();
    for (pos, id) in f.entries.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,entry_id,position) VALUES($1,$2,$3)")
            .bind(list_id)
            .bind(id)
            .bind(pos as i32 + 1)
            .execute(&pool)
            .await
            .unwrap();
    }
    let mut body = json!({
        "task_type":"longterm", "wordlist_ids":[list], "practice_mode":"mastery_v1",
        "daily_question_count":null, "schedule":null, "question_type":"multi_select_en_to_zh",
        "choice_policy":"multi_single_v1"
    });
    let path = "/api/v1/me/learning-plans";
    let preview = structured_request(&f, "POST", &format!("{path}/preview"), body.clone()).await;
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["name"] = json!("替代题检查");
    body["accept_partial_choice"] = json!(true);
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(&f, "POST", path, body).await;
    let polo: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::set_archived(&pool, polo, true).await;
    let page = structured_request(
        &f,
        "GET",
        "/api/v1/me/learning-plans?page=1&state=active",
        Value::Null,
    )
    .await;
    let card = &page["items"][0];
    assert_eq!(card["task"]["id"], plan["task"]["id"]);
    assert_eq!(card["current_cycle"]["available_remaining_count"], 6);
    assert_eq!(card["current_cycle"]["blocked_count"], 0);
    assert_eq!(card["today_available_count"], 6);
    let featured =
        structured_request(&f, "GET", "/api/v1/me/learning-plans/featured", Value::Null).await;
    assert_eq!(featured["plan"]["can_start"], true);
    let run = structured_request(
        &f,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
    )
    .await;
    assert_eq!(run["state"], "active");
}

#[sqlx::test]
async fn spelling_uses_only_the_frozen_accent_and_explicit_strong_weak_rows(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let entry = wordlists_support::next::published_entry(&pool, "can", &["罐头"]).await;
    fixture_list(&mut f, &[entry]).await;
    wordlists_support::next::republish(&pool, entry, |draft| {
        let editor = &mut draft["form_editor"];
        let rows = &mut editor["contents"][0]["regional_variants"]["uk"]["pronunciations"];
        let strong = Uuid::now_v7();
        rows[0]["style"] = json!("weak");
        rows[0]["dict_phonetic"] = json!("kən");
        rows.as_array_mut()
            .unwrap()
            .push(json!({"id":strong,"style":"strong","dict_phonetic":"kæn","actual_pron":"kæn"}));
        editor["pos"][0]["forms"][0]["regional_bindings"]["uk"]["pronunciations"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":Uuid::now_v7(),"content_slot_id":strong}));
    })
    .await;
    let mut input = json!({"question_type":"form_spelling_zh_to_en","practice_mode":"mastery_v1",
            "task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("强弱读");
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", input).await;
    let run = structured_request(
        &f,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            plan["task"]["id"].as_str().unwrap()
        ),
        learning_tasks_support::start_body(None),
    )
    .await;
    let path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = structured_request(&f, "GET", &path, Value::Null).await;
    let id = page["items"][0]["id"].as_str().unwrap();
    let endpoint = format!("{path}/{id}/audio?accent=");
    let us = structured_request(&f, "GET", &format!("{endpoint}us"), Value::Null).await;
    assert!(us.get("readings").is_none());
    let uk = structured_request(&f, "GET", &format!("{endpoint}uk"), Value::Null).await;
    assert_eq!(
        uk["readings"],
        json!([{"style":"strong","phonetic":"kæn","audio":null},{"style":"weak","phonetic":"kən","audio":null}])
    );
    let old = call_with_capabilities(
        &f,
        "GET",
        &format!("{endpoint}uk"),
        Value::Null,
        STRUCTURED_CAPS.trim_start_matches("practice-display-v1,"),
    )
    .await;
    assert_eq!(old.0, 200);
    assert!(old.1.get("readings").is_none());
}

#[sqlx::test]
async fn check_in_preserves_daily_batch_with_a_spelling_replacement(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let mut body = json!({"task_type":"daily","wordlist_ids":[list],"daily_question_count":2,"schedule":null,"question_type":"multi_select_en_to_zh","choice_policy":"mixed_tiered_v1"});
    let root = "/api/v1/me/learning-plans";
    let preview = structured_request(&f, "POST", &format!("{root}/preview"), body.clone()).await;
    body["name"] = json!("每日多选");
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    let plan = structured_request(&f, "POST", root, body).await;
    let path = format!("{root}/{}/runs", plan["task"]["id"].as_str().unwrap());
    let run = structured_request(&f, "POST", &path, learning_tasks_support::start_body(None)).await;
    let polo: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("UPDATE users SET status='disabled' WHERE id=$1")
        .bind(f.auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    wordlists_support::next::set_archived(&pool, polo, true).await;
    sqlx::query("UPDATE users SET status='active' WHERE id=$1")
        .bind(f.auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let (_, m) = call(&f, "GET", "/api/v1/me/check-ins", Value::Null).await;
    let replacement = structured_request(
        &f,
        "POST",
        &path,
        learning_tasks_support::start_body(run["id"].as_str()),
    )
    .await;
    assert_eq!(replacement["target_count"], 2);
    assert_eq!(m["days"][0]["total"], replacement["target_count"], "{m}");
}

async fn daily_with_withdrawn_option(pool: &PgPool, f: &Fixture, limit: i32) -> Value {
    let list = structured_cricket_list(pool, f).await;
    let list_id: Uuid = serde_json::from_value(list.clone()).unwrap();
    for (pos, id) in f.entries.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,entry_id,position) VALUES($1,$2,$3)")
            .bind(list_id)
            .bind(id)
            .bind(pos as i32 + 1)
            .execute(pool)
            .await
            .unwrap();
    }
    let mut body = json!({
        "task_type":"daily", "wordlist_ids":[list], "practice_mode":"mastery_v1",
        "daily_question_count":limit, "schedule":null, "question_type":"multi_select_en_to_zh",
        "choice_policy":"multi_single_v1"
    });
    let path = "/api/v1/me/learning-plans";
    let preview = structured_request(f, "POST", &format!("{path}/preview"), body.clone()).await;
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["name"] = json!("替代题检查");
    body["accept_partial_choice"] = json!(true);
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(f, "POST", path, body).await;
    let polo: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
            .fetch_one(pool)
            .await
            .unwrap();
    wordlists_support::next::set_archived(pool, polo, true).await;

    plan
}

#[sqlx::test]
async fn study_board_recomputes_missing_spelling_supply_before_distractor_search(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let mut body = json!({
        "task_type":"daily", "wordlist_ids":[list], "practice_mode":"mastery_v1",
        "daily_question_count":2, "schedule":null, "question_type":"multi_select_en_to_zh",
        "choice_policy":"mixed_tiered_v1"
    });
    let root = "/api/v1/me/learning-plans";
    let preview = structured_request(&f, "POST", &format!("{root}/preview"), body.clone()).await;
    body["name"] = json!("同步替补");
    body["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    let plan = structured_request(&f, "POST", root, body).await;
    let cycle: Uuid = serde_json::from_value(plan["current_cycle"]["id"].clone()).unwrap();
    let polo: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::set_archived(&pool, polo, true).await;
    let lost: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycle_units WHERE cycle_id=$1 AND NOT check_in_available(answer_snapshot,true)")
        .bind(cycle).fetch_one(&pool).await.unwrap();
    assert_eq!(lost, 2);
    sqlx::query("DELETE FROM study_replacement_cache WHERE cycle_id=$1")
        .bind(cycle)
        .execute(&pool)
        .await
        .unwrap();
    let mut gate = pool.begin().await.unwrap();
    // Public spelling replacements need neither the distractor search nor
    // documents owned by a private practice grant.
    sqlx::query("LOCK TABLE dictionary.choice_semantics, private_practice.documents IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let path = "/api/v1/me/study-tasks";
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        structured_request(&f, "GET", path, Value::Null),
    )
    .await;
    gate.rollback().await.unwrap();
    let page = read.expect("both missing targets have live spelling replacements");
    assert_eq!(page["items"][0]["total"], 2);
    assert_eq!(page["items"][0]["blocked"], false);

    // The previously unambiguous clue now names another word too.
    wordlists_support::next::published_entry(&pool, "rival", &["板球"]).await;
    let changed = structured_request(&f, "GET", path, Value::Null).await;
    assert_eq!(changed["items"][0]["total"], 1, "{changed}");
    assert_eq!(changed["items"][0]["blocked"], true);
    let detail = structured_request(
        &f,
        "GET",
        &format!("{root}/{}", plan["task"]["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(
        changed["items"][0]["total"],
        detail["today_available_count"]
    );
    assert_eq!(
        changed["items"][0]["blocked"],
        detail["current_cycle"]["blocked_count"].as_i64().unwrap() > 0
    );
}

#[sqlx::test]
async fn study_board_cold_mastery_skips_only_irrelevant_replacements(pool: PgPool) {
    let f = fixture(&pool).await;
    let plan = daily_with_withdrawn_option(&pool, &f, 2).await;
    let cycle: Uuid = serde_json::from_value(plan["current_cycle"]["id"].clone()).unwrap();
    let board = "/api/v1/me/study-tasks";
    let clear = || {
        sqlx::query("DELETE FROM study_replacement_cache WHERE cycle_id=$1")
            .bind(cycle)
            .execute(&pool)
    };
    clear().await.unwrap();
    // Enough for today, but replacements alone determine the blocked flag.
    let before = structured_request(&f, "GET", board, Value::Null).await;
    assert_eq!(before["items"][0]["blocked"], false, "{before}");
    assert_eq!(before["items"][0]["total"], 2);
    assert_eq!(clear().await.unwrap().rows_affected(), 1);

    // One lost membership cannot be repaired by replacing a distractor.
    sqlx::query("UPDATE wordlist_items SET learning_membership_id=gen_random_uuid()
                 WHERE wordlist_id=(SELECT source_wordlist_id FROM learning_cycle_units WHERE cycle_id=$1 LIMIT 1)
                   AND entry_id=$2")
        .bind(cycle).bind(f.entries[0]).execute(&pool).await.unwrap();
    let detail = structured_request(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            plan["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(detail["today_available_count"], 2, "{detail}");
    assert_eq!(detail["current_cycle"]["blocked_count"], 1);
    let (page, overview) = tokio::join!(
        structured_request(&f, "GET", board, Value::Null),
        structured_request(&f, "GET", "/api/v1/me/study-overview", Value::Null)
    );
    assert_eq!(overview["featured"], page["items"][0]);
    assert_eq!(page["items"][0]["blocked"], true);
    assert_eq!(page["items"][0]["total"], 2);
    assert_eq!(
        clear().await.unwrap().rows_affected(),
        0,
        "a capped, definitely blocked board should not rebuild the cache"
    );
}

#[sqlx::test]
async fn check_in_counts_single_choice_replacements(pool: PgPool) {
    let f = fixture(&pool).await;
    let plan = daily_with_withdrawn_option(&pool, &f, 5).await;
    let path = "/api/v1/me/learning-plans";
    // Simulate a stale batch predating the calendar migration. No new
    // entry event or visit to a practice page should be required.
    let tid: Uuid = serde_json::from_value(plan["task"]["id"].clone()).unwrap();
    sqlx::query("DELETE FROM check_in_replacements WHERE task_id=$1")
        .bind(tid)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM study_replacement_cache WHERE cycle_id IN (SELECT id FROM learning_cycles WHERE task_id=$1)")
        .bind(tid).execute(&pool).await.unwrap();
    let board = "/api/v1/me/study-tasks";
    let live = structured_request(&f, "GET", board, Value::Null).await;
    assert_eq!(live["items"][0]["total"], 5, "{live}");
    sqlx::query("SELECT check_in_personal($1,check_in_day(now()))")
        .bind(tid)
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::check_ins::backfill(&pool).await.unwrap();
    let projected = structured_request(&f, "GET", board, Value::Null).await;
    assert_eq!(projected, live);
    let overview = structured_request(&f, "GET", "/api/v1/me/study-overview", Value::Null).await;
    assert_eq!(overview["featured"], live["items"][0]);
    sqlx::query("UPDATE dictionary.datasets SET status='retired' WHERE status='active'")
        .execute(&pool)
        .await
        .unwrap();
    let cached_version = || {
        sqlx::query_scalar::<_, Value>(
        "SELECT version FROM study_replacement_cache WHERE cycle_id IN (SELECT id FROM learning_cycles WHERE task_id=$1)",
    ).bind(tid).fetch_one(&pool)
    };
    let prior = cached_version().await.unwrap();
    tsz_rust::check_ins::backfill(&pool).await.unwrap();
    let warmed = cached_version().await.unwrap();
    assert_ne!(
        prior, warmed,
        "a changed catalogue must be refreshed before the first board read"
    );
    sqlx::query("UPDATE learning_tasks SET name='改名后的计划',revision=revision+1 WHERE id=$1")
        .bind(tid)
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::check_ins::backfill(&pool).await.unwrap();
    let renamed = cached_version().await.unwrap();
    assert_ne!(renamed, warmed);
    let changed = structured_request(&f, "GET", board, Value::Null).await;
    assert_eq!(cached_version().await.unwrap(), renamed);
    let detail = structured_request(&f, "GET", &format!("{path}/{tid}"), Value::Null).await;
    assert_eq!(
        changed["items"][0]["total"], detail["today_available_count"],
        "{changed}"
    );
    sqlx::query("UPDATE dictionary.datasets SET status='active' WHERE version='choice-fixture'")
        .execute(&pool)
        .await
        .unwrap();
    let (_, m) = call(&f, "GET", "/api/v1/me/check-ins", Value::Null).await;
    let run = structured_request(
        &f,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        {
            let mut request = learning_tasks_support::start_body(None);
            request["expected_revision"] = detail["task"]["revision"].clone();
            request
        },
    )
    .await;
    assert_eq!(run["target_count"], 5, "{run}");
    assert_eq!(m["days"][0]["total"], run["target_count"], "{m}");
}
