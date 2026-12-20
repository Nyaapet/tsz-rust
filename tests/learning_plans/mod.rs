use crate::{account_deletion_support::call, learning_tasks_support::*};
use serde_json::{Value, json};
use sqlx::PgPool;
use tsz_rust::{auth::extract::AuthUser, state::AppState};
use uuid::Uuid;
mod regressions;
mod skills;
#[sqlx::test]
async fn mixed_custom_questions_are_included_in_platform_archive_impact(pool: PgPool) {
    use crate::wordlists_support::{admin, admin_call};
    let (state, auth, list) = fixture(&pool, 1).await;
    let state = state
        .with_smart_lexicon_v3_flags_for_test(tsz_rust::config::SmartLexiconV3Flags::all_enabled());
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap();
    let item = Uuid::now_v7();
    let content = json!({"word":"starlight","definition":"星光"});
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,1)",
    )
    .bind(list)
    .bind(item)
    .bind(&content)
    .execute(&pool)
    .await
    .unwrap();
    let membership: Uuid = sqlx::query_scalar(
        "SELECT learning_membership_id FROM wordlist_items WHERE wordlist_id=$1 AND item_id=$2",
    )
    .bind(list)
    .bind(item)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let run = open(&state, &auth, &plan).await;
    let page = questions(&state, &auth, &run).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["content_available"] == true)
    );
    let entry = crate::wordlists_support::historical_run_entry(&pool, list, entry, "apple").await;
    let actor = admin(&pool).await;
    let path = "/api/v1/admin/lexicon/entries/archive-impact";
    let body = json!({"entries":[{"id":entry,"base_revision":1,"base_lifecycle_revision":1}]});
    let impact = admin_call(&state, actor, "POST", path, body.clone()).await;
    assert_eq!(impact.0, 200, "{}", impact.1);
    assert_eq!(impact.1, json!({"wordlist_count":1,"active_run_count":1}));
    for (current_item, current_membership, current_content, expected_count) in [
        (Uuid::now_v7(), membership, content.clone(), 0),
        (item, Uuid::now_v7(), content.clone(), 0),
        (
            item,
            membership,
            json!({"word":"moonlight","definition":"月光"}),
            0,
        ),
        (item, membership, content.clone(), 1),
    ] {
        sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND entry_id IS NULL")
            .bind(list)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,learning_membership_id,custom_word,position) VALUES($1,$2,$3,$4,1)")
            .bind(list).bind(current_item).bind(current_membership).bind(current_content).execute(&pool).await.unwrap();
        let impact = admin_call(&state, actor, "POST", path, body.clone()).await;
        assert_eq!(impact.0, 200, "{}", impact.1);
        assert_eq!(impact.1["active_run_count"], expected_count);
    }
}
#[sqlx::test]
async fn saved_custom_whitespace_does_not_block_other_learning_sources(pool: PgPool) {
    let (state, auth, original) = fixture(&pool, 1).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(original)
            .fetch_one(&pool)
            .await
            .unwrap();
    let words = [
        ("  starlight\t\r\n", "星光"),
        ("ice\tcream", "冰淇淋"),
        ("\u{0001}", "不可拼写的控制字符"),
    ];
    let mut items = vec![json!({"entry_id":entry,"private_note":""})];
    items.extend(words.iter().map(|(word, definition)| json!({"item_id":Uuid::now_v7(),"custom_word":{"word":word,"definition":definition},"private_note":""})));
    let created = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        json!({"idempotency_key":Uuid::now_v7(),"name":"粘贴词面回归","items":items}),
    )
    .await;
    assert_eq!(created.0, 200, "{}", created.1);
    let list: Uuid = created.1["id"].as_str().unwrap().parse().unwrap();
    let saved: Vec<String> = sqlx::query_scalar("SELECT custom_word->>'word' FROM wordlist_items WHERE wordlist_id=$1 AND custom_word IS NOT NULL ORDER BY position")
        .bind(list).fetch_all(&pool).await.unwrap();
    assert_eq!(saved, words.map(|(word, _)| word.to_owned()));
    let preview = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview_body(list, None),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 3);
    assert_eq!(preview.1["exclusions"]["no_base_form"], 1);
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let run = open(&state, &auth, &plan).await;
    let page = questions(&state, &auth, &run).await;
    for q in page["items"].as_array().unwrap() {
        let expected = match q["prompt"]["definition"].as_str().unwrap() {
            "星光" => "starlight",
            "冰淇淋" => "ice cream",
            _ => "apple",
        };
        let answer = call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(q, expected),
        )
        .await;
        assert_eq!(answer.0, 200, "{}", answer.1);
        assert_eq!(answer.1["is_correct"], true);
        let accepted = &answer.1["question"]["feedback"]["accepted_answers"];
        if expected == "apple" {
            assert!(accepted.as_array().unwrap().contains(&json!(expected)));
        } else {
            assert_eq!(accepted, &json!([expected]));
        }
    }
    let persisted = get(&state, &auth, &plan).await;
    assert_eq!(persisted["current_cycle"]["covered_count"], 3);
    assert_eq!(persisted["current_run"]["state"], "completed");
}
#[sqlx::test]
async fn private_custom_wordlist_can_complete_a_learning_plan(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,0)",
    )
    .bind(list)
    .bind(Uuid::now_v7())
    .bind(json!({"word":"starlight","definition":"星光"}))
    .execute(&pool)
    .await
    .unwrap();
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    assert_eq!(plan["current_cycle"]["total_count"], 1);
    let run = open(&state, &auth, &plan).await;
    let page = questions(&state, &auth, &run).await;
    let question = &page["items"][0];
    assert_eq!(question["prompt"]["definition"], "星光");
    assert_eq!(question["content_available"], true);
    assert!(question["feedback"].is_null());
    assert!(!question.to_string().contains("starlight"));
    let (_, other) = crate::account_deletion_support::setup_bound(&pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(other.subject)
    .execute(&pool)
    .await
    .unwrap();
    let denied = call(
        &state,
        &other,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview_body(list, None),
    )
    .await;
    assert_eq!(denied.0, 409);
    assert_eq!(denied.1["code"], "learning_run_unavailable");
    assert!(!denied.1.to_string().contains("starlight"));
    let answer = call(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(question, "STARLIGHT"),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    assert_eq!(answer.1["question"]["feedback"]["is_correct"], true);
    let persisted = get(&state, &auth, &plan).await;
    assert_eq!(persisted["current_cycle"]["covered_count"], 1);
    assert_eq!(persisted["current_run"]["state"], "completed");

    let path = format!("/api/v1/me/wordlists/{list}/learning-progress");
    sqlx::query("UPDATE wordlist_items SET private_note='标记' WHERE wordlist_id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let (status, saved) = call(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["items"][0]["units"][0]["results"][0]["correct"], 1);
    for (word, definition) in [("starlight", "星辉"), ("moonlight", "星光")] {
        sqlx::query("UPDATE wordlist_items SET custom_word=$2 WHERE wordlist_id=$1")
            .bind(list)
            .bind(json!({"word":word,"definition":definition}))
            .execute(&pool)
            .await
            .unwrap();
        let (status, edited) = call(&state, &auth, "GET", &path, Value::Null).await;
        assert_eq!(status, 200, "{edited}");
        assert_eq!(
            edited["items"][0]["units"],
            json!([{"definition":definition,"results":[]}])
        );
    }
}
#[sqlx::test]
async fn custom_content_edits_hide_old_questions_and_block_stale_answers(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    let item = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,1)",
    )
    .bind(list)
    .bind(item)
    .bind(json!({"word":"starlight","definition":"星光"}))
    .execute(&pool)
    .await
    .unwrap();
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    assert_eq!(plan["current_cycle"]["total_count"], 3);
    let run = open(&state, &auth, &plan).await;
    let before = questions(&state, &auth, &run).await;
    let q = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["prompt"]["definition"] == "星光")
        .unwrap();
    sqlx::query("UPDATE wordlist_items SET custom_word=$2 WHERE item_id=$1")
        .bind(item)
        .bind(json!({"word":"moonlight","definition":"月光"}))
        .execute(&pool)
        .await
        .unwrap();
    let after = questions(&state, &auth, &run).await;
    let hidden = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == q["id"])
        .unwrap();
    assert_eq!(hidden["content_available"], false);
    assert!(hidden["prompt"].is_null());
    let answer = call(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(q, "starlight"),
    )
    .await;
    assert_eq!(answer.0, 409);
    assert_eq!(
        get(&state, &auth, &plan).await["current_cycle"]["blocked_count"],
        1
    );
}
#[sqlx::test]
async fn zh_to_en_plans_never_use_english_definitions_as_prompts(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let entry = list_entry(&pool, list).await;
    crate::wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][0]["definitions"]
            .as_array_mut()
            .unwrap()
            .retain(|row| row["locale"] == "en");
    })
    .await;
    for count in [Some(2), None] {
        let preview = call(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-plans/preview",
            preview_body(list, count),
        )
        .await;
        assert_eq!(preview.0, 200, "{}", preview.1);
        assert_eq!(
            preview.1["eligible_count"], 0,
            "English-only content must not become a zh_to_en question: {}",
            preview.1
        );
        assert_eq!(preview.1["exclusions"]["no_chinese_definition"], 1);
        assert_eq!(preview.1["can_create"], false);
        let mut mixed = preview_body(list, count);
        mixed["question_type"] = json!("choice_zh_to_en");
        let mixed = tsz_rust::learning_tasks::plans::preview(
            &pool,
            &auth,
            serde_json::from_value(mixed).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(mixed.eligible_count, 0);
        assert_eq!(mixed.exclusions.no_chinese_definition, 1);
        assert!(!mixed.can_create);
        assert!(
            mixed
                .reasons
                .iter()
                .any(|reason| reason.contains("没有可出题内容")),
            "{:?}",
            mixed.reasons
        );
    }
    crate::wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][0]["definitions"].as_array_mut().unwrap().push(json!({
            "id":Uuid::now_v7(),"locale":"zh-Hans","style":"definition","text":"苹果","level":"C2","grammar_unbound":true
        }));
    }).await;
    for count in [Some(2), None] {
        let (plan, _) = create_plan(&state, &auth, list, count).await;
        let run = open(&state, &auth, &plan).await;
        let page = questions(&state, &auth, &run).await;
        assert_eq!(page["items"][0]["prompt"]["definition"], "苹果");
        let answer = call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&page["items"][0], "apple"),
        )
        .await;
        assert_eq!(answer.0, 200, "{}", answer.1);
        assert_eq!(answer.1["is_correct"], true);
    }
}
#[sqlx::test]
async fn level_and_context_do_not_exclude_private_wordlist_content(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let entry = list_entry(&pool, list).await;
    crate::wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][0]["depends_on_context"] = json!(true);
        draft["senses"][0]["definitions"][0]["level"] = json!("C2");
    })
    .await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    assert_eq!(plan["current_cycle"]["total_count"], 1);
    let run = open(&state, &auth, &plan).await;
    let q = questions(&state, &auth, &run).await;
    assert_eq!(q["items"][0]["content_available"], true);
    let answer = call(
        &state,
        &auth,
        "POST",
        &answer_path(&run),
        answer_body(&q["items"][0], "apple"),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    assert_eq!(answer.1["is_correct"], true);
}
async fn list_entry(pool: &PgPool, list: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn fixture(pool: &PgPool, count: usize) -> (AppState, AuthUser, Uuid) {
    let (state, auth) = crate::account_deletion_support::setup_bound(pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(auth.subject)
    .execute(pool)
    .await
    .unwrap();
    let glosses: Vec<_> = (0..count).map(|i| format!("第{i}个中文释义")).collect();
    let texts: Vec<_> = glosses.iter().map(String::as_str).collect();
    // Keep each authored word within the editor's node limit while creating the full plan.
    let mut entries = Vec::new();
    for (index, batch) in texts.chunks(100).enumerate() {
        let headword = if index == 0 {
            "apple".to_owned()
        } else {
            format!("orchard{index}")
        };
        entries.push(crate::wordlists_support::next::published_entry(pool, &headword, batch).await);
    }
    let (status, created) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        crate::wordlists_support::create_body(&entries),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let list = serde_json::from_value(created["id"].clone()).unwrap();
    (state, auth, list)
}
fn preview_body(list: Uuid, n: Option<i32>) -> Value {
    json!({"task_type":if n.is_some(){"daily"}else{"longterm"},"wordlist_ids":[list],"daily_question_count":n,"schedule":null})
}
async fn create_plan(
    state: &AppState,
    auth: &AuthUser,
    list: Uuid,
    n: Option<i32>,
) -> (Value, Value) {
    let mut body = preview_body(list, n);
    let p = call(
        state,
        auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(p.0, 200, "{}", p.1);
    body["name"] = json!("覆盖计划");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let r = call(
        state,
        auth,
        "POST",
        "/api/v1/me/learning-plans",
        body.clone(),
    )
    .await;
    assert_eq!(r.0, 200, "{}", r.1);
    (r.1, body)
}
async fn open(state: &AppState, auth: &AuthUser, plan: &Value) -> Value {
    let r = call(
        state,
        auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            plan["task"]["id"].as_str().unwrap()
        ),
        start_body(None),
    )
    .await;
    assert_eq!(r.0, 200, "{}", r.1);
    r.1
}
async fn answer_n(state: &AppState, auth: &AuthUser, r: &Value, n: usize) {
    let mut remaining = n;
    for page in 1..=100 {
        let q = call(
            state,
            auth,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions?page={page}&page_size=50",
                r["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        assert_eq!(q.0, 200, "{}", q.1);
        for item in q.1["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|q| q["answered"] == false && q["content_available"] == true)
        {
            if remaining == 0 {
                return;
            }
            let a = call(
                state,
                auth,
                "POST",
                &answer_path(r),
                answer_body(item, "错误答案"),
            )
            .await;
            assert_eq!(a.0, 200, "{}", a.1);
            remaining -= 1;
        }
        if remaining == 0 {
            return;
        }
    }
    panic!("not enough questions");
}
async fn get(state: &AppState, auth: &AuthUser, p: &Value) -> Value {
    let r = call(
        state,
        auth,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            p["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(r.0, 200, "{}", r.1);
    r.1
}
async fn previous_day(pool: &PgPool, p: &Value) {
    let id: Uuid = p["task"]["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE learning_runs SET business_day=business_day-1,window_start=window_start-interval '1 day',window_end=window_end-interval '1 day',expires_at=expires_at-interval '1 day' WHERE task_id=$1").bind(id).execute(pool).await.unwrap();
    sqlx::query("UPDATE learning_completions SET business_day=business_day-1,completed_at=completed_at-interval '1 day' WHERE task_id=$1").bind(id).execute(pool).await.unwrap();
    sqlx::query("UPDATE learning_cycles SET completed_at=completed_at-interval '1 day' WHERE task_id=$1 AND completed_at IS NOT NULL").bind(id).execute(pool).await.unwrap();
}
#[sqlx::test]
async fn coverage_tail_partial_days_and_persistent_receipts(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 235).await;
    let (p, body) = create_plan(&state, &auth, list, Some(100)).await;
    assert_eq!(p["current_cycle"]["total_count"], 235);
    assert_eq!(
        call(&state, &auth, "POST", "/api/v1/me/learning-plans", body)
            .await
            .1["task"]["id"],
        p["task"]["id"]
    );
    let legacy = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/learning-tasks",
        Value::Null,
    )
    .await;
    assert_eq!(legacy.0, 409);
    assert!(legacy.1.to_string().contains("刷新"));
    let r = open(&state, &auth, &p).await;
    assert_eq!(r["target_count"], 100);
    answer_n(&state, &auth, &r, 60).await;
    let progress = get(&state, &auth, &p).await;
    assert_eq!(progress["current_cycle"]["covered_count"], 60);
    assert_eq!(progress["today_available_count"], 40);
    assert_eq!(progress["estimated_learning_days"], 3);
    previous_day(&pool, &p).await;
    let r2 = open(&state, &auth, &p).await;
    assert_eq!(r2["target_count"], 100);
    answer_n(&state, &auth, &r2, 100).await;
    previous_day(&pool, &p).await;
    let r3 = open(&state, &auth, &p).await;
    assert_eq!(r3["target_count"], 75);
    answer_n(&state, &auth, &r3, 75).await;
    let done = get(&state, &auth, &p).await;
    assert_eq!(done["current_cycle"]["state"], "completed");
    assert_eq!(done["current_cycle"]["covered_count"], 235);
    let duplicates:i64=sqlx::query_scalar("SELECT count(*)-count(DISTINCT cycle_unit_id) FROM learning_answers WHERE cycle_unit_id IS NOT NULL").fetch_one(&pool).await.unwrap();
    assert_eq!(duplicates, 0);
    let path = format!(
        "/api/v1/me/learning-plans/{}/cycles",
        p["task"]["id"].as_str().unwrap()
    );
    let mut input = json!({"operation":"next","after_cycle_id":done["current_cycle"]["id"],"expected_revision":1});
    let preview = call(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        input.clone(),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert!(preview.1["earliest_day"].as_str().unwrap() > done["business_day"].as_str().unwrap());
    previous_day(&pool, &p).await;
    let preview = call(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        input.clone(),
    )
    .await;
    assert_eq!(preview.1["earliest_day"], done["business_day"]);
    input["preview_fingerprint"] = preview.1["preview"]["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let (a, b) = tokio::join!(
        call(&state, &auth, "POST", &path, input.clone()),
        call(&state, &auth, "POST", &path, input.clone())
    );
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(a.1["id"], b.1["id"]);
    input["operation"] = json!("restart_blocked");
    assert_eq!(call(&state, &auth, "POST", &path, input).await.0, 409);
    let mut tx = pool.begin().await.unwrap();
    assert!(
        sqlx::raw_sql(include_str!(
            "../../migrations/20261018130000_learning_coverage.down.sql"
        ))
        .execute(&mut *tx)
        .await
        .is_err()
    );
    tx.rollback().await.unwrap();
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycles")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
#[sqlx::test]
async fn plan_dates_fingerprint_and_short_tail(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 35).await;
    let mut body = preview_body(list, Some(100));
    let p = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    let day = p.1["business_day"].clone();
    body["schedule"] = json!({"start_date":day,"end_date":day});
    let p = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(p.1["can_create"], true, "{}", p.1);
    assert_eq!(p.1["estimated_learning_days"], 1);
    body["name"] = json!("尾量任务");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let (created, replay) = tokio::join!(
        call(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-plans",
            body.clone(),
        ),
        call(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-plans",
            body.clone(),
        )
    );
    assert_eq!(created.0, 200, "{}", created.1);
    assert_eq!(replay.0, 200, "{}", replay.1);
    assert_eq!(created.1["task"], replay.1["task"]);
    assert_eq!(created.1["current_cycle"], replay.1["current_cycle"]);
    let mut changed = body.clone();
    changed["name"] = json!("不同内容");
    assert_eq!(
        call(&state, &auth, "POST", "/api/v1/me/learning-plans", changed)
            .await
            .0,
        409
    );
    let r = open(&state, &auth, &created.1).await;
    assert_eq!(r["target_count"], 35);
    answer_n(&state, &auth, &r, 35).await;
    assert_eq!(
        get(&state, &auth, &created.1).await["current_cycle"]["state"],
        "completed"
    );
    body["idempotency_key"] = json!(Uuid::now_v7());
    sqlx::query("UPDATE student_profiles SET english_variant='AmE' WHERE user_id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&state, &auth, "POST", "/api/v1/me/learning-plans", body)
            .await
            .0,
        409
    );
}

#[sqlx::test]
async fn covered_source_loss_does_not_block_other_answers_and_pending_loss_keeps_total(
    pool: PgPool,
) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let extra = crate::wordlists_support::next::full_entry(&pool, "banana").await;
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,entry_id,position) VALUES($1,$2,$2,1)",
    )
    .bind(list)
    .bind(extra)
    .execute(&pool)
    .await
    .unwrap();
    let (p, _) = create_plan(&state, &auth, list, Some(4)).await;
    let r = open(&state, &auth, &p).await;
    let qs = questions(&state, &auth, &r).await;
    let first = &qs["items"][0];
    let answered = call(
        &state,
        &auth,
        "POST",
        &answer_path(&r),
        answer_body(first, "wrong"),
    )
    .await;
    assert_eq!(answered.0, 200, "{}", answered.1);
    let entry: Uuid = sqlx::query_scalar("SELECT entry_id FROM learning_questions WHERE id=$1")
        .bind(first["id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    crate::wordlists_support::next::set_archived(&pool, entry, true).await;
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["current_cycle"]["total_count"], 4);
    assert_eq!(d["current_cycle"]["covered_count"], 1);
    assert_eq!(d["current_cycle"]["blocked_count"], 1);
    assert!(d["estimated_learning_days"].is_null());
    answer_n(&state, &auth, &r, 2).await;
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["current_cycle"]["covered_count"], 3);
    assert_eq!(d["current_run"]["state"], "active");
    assert!(d["current_run"]["completion_id"].is_null());
    let invisible = questions(&state, &auth, &r).await;
    assert_eq!(invisible["items"][0]["answered"], true);
    assert!(invisible["items"][0]["prompt"].is_null());
    crate::wordlists_support::next::set_archived(&pool, entry, false).await;
    assert_eq!(
        get(&state, &auth, &p).await["current_cycle"]["blocked_count"],
        1
    );
    let path = format!(
        "/api/v1/me/learning-plans/{}/cycles",
        p["task"]["id"].as_str().unwrap()
    );
    let mut input = json!({"operation":"restart_blocked","after_cycle_id":d["current_cycle"]["id"],"expected_revision":1});
    let preview = call(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        input.clone(),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert!(preview.1["earliest_day"].as_str().unwrap() > d["business_day"].as_str().unwrap());
    input["preview_fingerprint"] = preview.1["preview"]["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let new = call(&state, &auth, "POST", &path, input.clone()).await;
    assert_eq!(new.0, 200, "{}", new.1);
    assert_eq!(new.1["covered_count"], 0);
    assert_eq!(
        call(&state, &auth, "POST", &path, input).await.1["id"],
        new.1["id"]
    );
    let blocked = call(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            p["task"]["id"].as_str().unwrap()
        ),
        start_body(None),
    )
    .await;
    assert_eq!(blocked.0, 409);
}

#[sqlx::test]
async fn final_current_question_permission_check_rolls_back_answer_and_cycle(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let (p, _) = create_plan(&state, &auth, list, None).await;
    let r = open(&state, &auth, &p).await;
    sqlx::raw_sql("CREATE FUNCTION test_revoke_answer() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE lexicon_next.entries SET status='archived', lifecycle_revision=lifecycle_revision+1 WHERE id=(SELECT entry_id FROM learning_questions WHERE id=NEW.question_id); RETURN NEW; END $$; CREATE TRIGGER test_revoke_answer AFTER INSERT ON learning_answers FOR EACH ROW EXECUTE FUNCTION test_revoke_answer();").execute(&pool).await.unwrap();
    let qs = questions(&state, &auth, &r).await;
    let a = call(
        &state,
        &auth,
        "POST",
        &answer_path(&r),
        answer_body(&qs["items"][0], "wrong"),
    )
    .await;
    assert_eq!(a.0, 409, "{}", a.1);
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["current_cycle"]["covered_count"], 0);
    assert_eq!(d["current_cycle"]["state"], "active");
    assert!(d["current_run"]["completion_id"].is_null());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_answers")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn deletion_grace_completion_archives_and_cancels_remaining_cycle(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    sqlx::query("UPDATE wordlists SET state='published' WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let (p, _) = create_plan(&state, &auth, list, Some(1)).await;
    let r = open(&state, &auth, &p).await;
    sqlx::query("INSERT INTO wordlist_deletion_events(id,wordlist_id,deleted_at,grace_until,prior_state,public_generation) VALUES($1,$2,clock_timestamp(),clock_timestamp()+interval '7 days','published',0)").bind(Uuid::now_v7()).bind(list).execute(&pool).await.unwrap();
    sqlx::query("UPDATE wordlists SET deleted_at=clock_timestamp(),state='draft' WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["current_cycle"]["blocked_count"], 1);
    assert_eq!(d["can_start"], true);
    answer_n(&state, &auth, &r, 1).await;
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["task"]["state"], "archived");
    assert_eq!(d["current_cycle"]["state"], "cancelled");
    assert_eq!(d["current_cycle"]["covered_count"], 1);
    assert_eq!(d["current_run"]["state"], "completed");
    assert_eq!(d["can_start"], false);
}

#[sqlx::test]
async fn directory_selection_expands_deduplicates_and_requires_current_version(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let path = "/api/v1/me/wordlist-library/owned";
    let listing = call(&state, &auth, "GET", path, Value::Null).await;
    assert_eq!(listing.0, 200, "{}", listing.1);
    let folder = call(
        &state,
        &auth,
        "POST",
        &format!("{path}/folders"),
        json!({"expected_version":listing.1["version"],"parent_id":null,"name":"学习目录"}),
    )
    .await;
    assert_eq!(folder.0, 204, "{}", folder.1);
    let folder: Uuid = sqlx::query_scalar(
        "SELECT id FROM wordlist_library_nodes WHERE user_id=$1 AND wordlist_id IS NULL",
    )
    .bind(auth.subject)
    .fetch_one(&pool)
    .await
    .unwrap();
    let child:Uuid=sqlx::query_scalar("UPDATE wordlist_library_nodes SET parent_id=$2,revision=revision+1 WHERE wordlist_id=$1 AND user_id=$3 RETURNING id").bind(list).bind(folder).bind(auth.subject).fetch_one(&pool).await.unwrap();
    let stale = call(
        &state,
        &auth,
        "POST",
        &format!("{path}/selection"),
        json!({"expected_version":listing.1["version"],"node_ids":[folder,child]}),
    )
    .await;
    assert_eq!(stale.0, 409);
    let listing = call(&state, &auth, "GET", path, Value::Null).await;
    let chosen = call(
        &state,
        &auth,
        "POST",
        &format!("{path}/selection"),
        json!({"expected_version":listing.1["version"],"node_ids":[folder,child]}),
    )
    .await;
    assert_eq!(chosen.0, 200, "{}", chosen.1);
    assert_eq!(chosen.1["wordlists"].as_array().unwrap().len(), 1);
    assert_eq!(chosen.1["wordlists"][0]["id"], list.to_string());
}

#[sqlx::test]
async fn zero_answer_restart_can_start_today_and_cannot_reset_used_quota(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let (p, _) = create_plan(&state, &auth, list, Some(1)).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query(
        "UPDATE wordlist_items SET learning_membership_id=gen_random_uuid() WHERE wordlist_id=$1",
    )
    .bind(list)
    .execute(&pool)
    .await
    .unwrap();
    let path = format!(
        "/api/v1/me/learning-plans/{}/cycles",
        p["task"]["id"].as_str().unwrap()
    );
    let mut input = json!({"operation":"restart_blocked","after_cycle_id":p["current_cycle"]["id"],"expected_revision":1});
    let preview = call(
        &state,
        &auth,
        "POST",
        &format!("{path}/preview"),
        input.clone(),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["earliest_day"], p["business_day"]);
    input["preview_fingerprint"] = preview.1["preview"]["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let result = call(&state, &auth, "POST", &path, input).await;
    assert_eq!(result.0, 200, "{}", result.1);
    let r = open(&state, &auth, &p).await;
    answer_n(&state, &auth, &r, 1).await;
    // Replacing a membership invalidates only remaining units; it never erases today's completion.
    sqlx::query("UPDATE wordlist_items SET learning_membership_id=gen_random_uuid() WHERE wordlist_id=$1 AND entry_id=$2").bind(list).bind(entry).execute(&pool).await.unwrap();
    let d = get(&state, &auth, &p).await;
    let preview=call(&state,&auth,"POST",&format!("{path}/preview"),json!({"operation":"restart_blocked","after_cycle_id":d["current_cycle"]["id"],"expected_revision":1})).await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert!(preview.1["earliest_day"].as_str().unwrap() > p["business_day"].as_str().unwrap());
}

pub(crate) async fn controlled_clock(pool: &PgPool) -> PgPool {
    sqlx::raw_sql("CREATE SCHEMA plan_clock; CREATE TABLE plan_clock.instant(at timestamptz NOT NULL); INSERT INTO plan_clock.instant VALUES('2026-10-17T06:00:00Z'); CREATE FUNCTION plan_clock.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE AS 'SELECT at FROM plan_clock.instant';").execute(pool).await.unwrap();
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(6)
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO plan_clock,public,pg_catalog")
                    .execute(c)
                    .await?;
                Ok(())
            })
        })
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap()
}
#[sqlx::test]
async fn full_round_has_100_100_35_without_cross_day_duplicates(pool: PgPool) {
    let timed = controlled_clock(&pool).await;
    let (state, auth, list) = fixture(&timed, 235).await;
    let (p, _) = create_plan(&state, &auth, list, Some(100)).await;
    for (day, count) in [(17, 100), (18, 100), (19, 35)] {
        sqlx::query("UPDATE plan_clock.instant SET at=$1::text::timestamptz")
            .bind(format!("2026-10-{day}T06:00:00Z"))
            .execute(&timed)
            .await
            .unwrap();
        let r = open(&state, &auth, &p).await;
        assert_eq!(r["target_count"], count);
        assert_eq!(open(&state, &auth, &p).await["id"], r["id"]);
        answer_n(&state, &auth, &r, count as usize).await;
        assert_eq!(open(&state, &auth, &p).await["id"], r["id"]);
    }
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["current_cycle"]["covered_count"], 235);
    assert_eq!(d["current_cycle"]["state"], "completed");
    timed.close().await;
}
#[sqlx::test]
async fn partial_previous_day_coverage_never_becomes_reward_credit_and_short_tail_completes(
    pool: PgPool,
) {
    let timed = controlled_clock(&pool).await;
    sqlx::raw_sql(include_str!("../../ops/enable-learning-rewards.sql"))
        .execute(&timed)
        .await
        .unwrap();
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-18T06:00:00Z'")
        .execute(&timed)
        .await
        .unwrap();
    let (state, auth, list) = fixture(&timed, 15).await;
    let (p, _) = create_plan(&state, &auth, list, Some(10)).await;
    let r = open(&state, &auth, &p).await;
    answer_n(&state, &auth, &r, 6).await;
    let reward = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/coins/learning-rewards",
        Value::Null,
    )
    .await;
    assert_eq!(reward.1["qualifying_units"], 0);
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-19T06:00:00Z'")
        .execute(&timed)
        .await
        .unwrap();
    let tail = open(&state, &auth, &p).await;
    assert_eq!(tail["target_count"], 9);
    answer_n(&state, &auth, &tail, 9).await;
    assert_eq!(
        get(&state, &auth, &p).await["current_cycle"]["state"],
        "completed"
    );
    let reward = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/coins/learning-rewards",
        Value::Null,
    )
    .await;
    assert_eq!(reward.1["qualifying_units"], 9);
    assert_eq!(reward.1["status"], "in_progress");
    assert_eq!(reward.1["awarded_amount"], "0");
    let (p2, _) = create_plan(&state, &auth, list, Some(1)).await;
    let r = open(&state, &auth, &p2).await;
    answer_n(&state, &auth, &r, 1).await;
    let reward = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/coins/learning-rewards",
        Value::Null,
    )
    .await;
    assert_eq!(reward.1["qualifying_units"], 10);
    assert_eq!(reward.1["awarded_amount"], "5");
    timed.close().await;
}

#[sqlx::test]
async fn optional_schedule_gates_start_and_end_and_rechecks_last_answer_time(pool: PgPool) {
    let timed = controlled_clock(&pool).await;
    let (state, auth, list) = fixture(&timed, 2).await;
    let mut body = preview_body(list, Some(2));
    body["schedule"] = json!({"start_date":"2026-10-18","end_date":"2026-10-18"});
    let preview = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(preview.1["can_create"], true);
    body["name"] = json!("边界计划");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let p = call(&state, &auth, "POST", "/api/v1/me/learning-plans", body).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["status"], "not_started");
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        p.1["task"]["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&state, &auth, "POST", &path, start_body(None)).await.0,
        409
    );
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-18T19:59:59Z'")
        .execute(&timed)
        .await
        .unwrap();
    let r = open(&state, &auth, &p.1).await;
    let qs = questions(&state, &auth, &r).await;
    let first = answer_body(&qs["items"][0], "wrong");
    assert_eq!(
        call(&state, &auth, "POST", &answer_path(&r), first.clone())
            .await
            .0,
        200
    );
    sqlx::raw_sql("CREATE FUNCTION test_cross_plan_end() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE plan_clock.instant SET at=at+interval '2 seconds'; RETURN NEW; END $$; CREATE TRIGGER test_cross_plan_end AFTER INSERT ON learning_answers FOR EACH ROW EXECUTE FUNCTION test_cross_plan_end();").execute(&timed).await.unwrap();
    let last = answer_body(&qs["items"][1], "wrong");
    assert_eq!(
        call(&state, &auth, "POST", &answer_path(&r), last.clone())
            .await
            .0,
        409
    );
    let d = get(&state, &auth, &p.1).await;
    assert_eq!(d["current_cycle"]["covered_count"], 1);
    assert!(d["current_run"]["completion_id"].is_null());
    sqlx::raw_sql("DROP TRIGGER test_cross_plan_end ON learning_answers; DROP FUNCTION test_cross_plan_end(); UPDATE plan_clock.instant SET at='2026-10-18T20:00:00Z';").execute(&timed).await.unwrap();
    assert_eq!(get(&state, &auth, &p.1).await["status"], "schedule_ended");
    assert_eq!(
        call(&state, &auth, "POST", &path, start_body(None)).await.0,
        409
    );
    assert_eq!(
        call(&state, &auth, "POST", &answer_path(&r), last).await.0,
        409
    );
    assert_eq!(
        call(&state, &auth, "POST", &answer_path(&r), first).await.0,
        200
    );
    timed.close().await;
}

#[sqlx::test]
async fn blocked_source_can_shorten_a_future_daily_batch_without_completing_the_cycle(
    pool: PgPool,
) {
    let timed = controlled_clock(&pool).await;
    let (state, auth, list) = fixture(&timed, 2).await;
    let blocked_entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&timed)
            .await
            .unwrap();
    let extra = crate::wordlists_support::next::full_entry(&timed, "banana").await;
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,entry_id,position) VALUES($1,$2,$2,1)",
    )
    .bind(list)
    .bind(extra)
    .execute(&timed)
    .await
    .unwrap();
    let (p, _) = create_plan(&state, &auth, list, Some(3)).await;
    let first = open(&state, &auth, &p).await;
    assert_eq!(first["target_count"], 3);
    crate::wordlists_support::next::set_archived(&timed, blocked_entry, true).await;
    answer_n(&state, &auth, &first, 1).await;
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["current_run"]["target_count"], 3);
    assert!(d["current_run"]["completion_id"].is_null());
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-18T06:00:00Z'")
        .execute(&timed)
        .await
        .unwrap();
    let next = open(&state, &auth, &p).await;
    assert_eq!(next["target_count"], 1);
    answer_n(&state, &auth, &next, 1).await;
    let d = get(&state, &auth, &p).await;
    assert_eq!(d["current_run"]["state"], "completed");
    assert_eq!(d["current_cycle"]["state"], "active");
    assert_eq!(d["current_cycle"]["total_count"], 4);
    assert_eq!(d["current_cycle"]["covered_count"], 2);
    assert_eq!(d["current_cycle"]["blocked_count"], 2);
    assert!(d["estimated_learning_days"].is_null());
    timed.close().await;
}

#[sqlx::test]
async fn existing_plan_metadata_survives_a_large_source_append(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let (p, _) = create_plan(&state, &auth, list, Some(1)).await;
    let legacy = create(&state, &auth, list, "longterm").await;
    // A later append can make a saved source exceed the new-plan size limit.
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) SELECT $1,gen_random_uuid(),jsonb_build_object('word','extra'||n::text,'definition','补充'),n FROM generate_series(1,1000) n")
        .bind(list).execute(&pool).await.unwrap();
    let detail = get(&state, &auth, &p).await;
    assert_eq!(detail["current_cycle"]["total_count"], 2);
    assert_eq!(detail["sources"][0]["item_count"], 1001);
    let listing = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/learning-plans",
        Value::Null,
    )
    .await;
    assert_eq!(listing.0, 200, "{}", listing.1);
    assert_eq!(listing.1["items"].as_array().unwrap().len(), 2);
    let old = call(
        &state,
        &auth,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            legacy["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(old.0, 200, "{}", old.1);
    let r = open(&state, &auth, &p).await;
    assert_eq!(r["target_count"], 1);
}

#[sqlx::test]
async fn legacy_list_rechecks_policy_after_an_earlier_guard_transaction(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    tsz_rust::learning_tasks::plans::require_legacy(&pool, &auth, None)
        .await
        .unwrap();
    let _ = create_plan(&state, &auth, list, Some(1)).await;
    let query = tsz_rust::learning_tasks::dto::LearningPageQuery {
        page: None,
        page_size: None,
        state: None,
    };
    let result = tsz_rust::learning_tasks::service::list(&pool, &auth, query).await;
    assert!(
        result.is_err(),
        "a coverage task created after the earlier guard must not be encoded as a legacy list item"
    );
}

#[sqlx::test]
async fn cycle_candidate_lock_wait_cannot_cross_the_last_scheduled_day(pool: PgPool) {
    let timed = controlled_clock(&pool).await;
    let (state, auth, list) = fixture(&timed, 2).await;
    let mut body = preview_body(list, Some(10));
    body["schedule"] = json!({"start_date":"2026-10-17","end_date":"2026-10-18"});
    let p = call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    body["name"] = json!("续轮边界");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let created = call(&state, &auth, "POST", "/api/v1/me/learning-plans", body).await;
    assert_eq!(created.0, 200, "{}", created.1);
    let p = created.1;
    let run = open(&state, &auth, &p).await;
    answer_n(&state, &auth, &run, 2).await;
    let extra = crate::wordlists_support::next::full_entry(&timed, "banana").await;
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,entry_id,position) VALUES($1,$2,$2,1)",
    )
    .bind(list)
    .bind(extra)
    .execute(&timed)
    .await
    .unwrap();
    let path = format!(
        "/api/v1/me/learning-plans/{}/cycles",
        p["task"]["id"].as_str().unwrap()
    );
    let input =
        json!({"operation":"next","after_cycle_id":p["current_cycle"]["id"],"expected_revision":1});
    for create in [true, false] {
        sqlx::query("UPDATE plan_clock.instant SET at='2026-10-18T19:59:59Z'")
            .execute(&timed)
            .await
            .unwrap();
        let preview = call(
            &state,
            &auth,
            "POST",
            &format!("{path}/preview"),
            input.clone(),
        )
        .await;
        assert_eq!(preview.0, 200, "{}", preview.1);
        let mut request = input.clone();
        let url = if create {
            request["idempotency_key"] = json!(Uuid::now_v7());
            request["preview_fingerprint"] = preview.1["preview"]["preview_fingerprint"].clone();
            path.clone()
        } else {
            format!("{path}/preview")
        };
        let mut blocker = timed.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        sqlx::query("SELECT id FROM lexicon_next.entries WHERE id=$1 FOR UPDATE")
            .bind(extra)
            .execute(&mut *blocker)
            .await
            .unwrap();
        let release = async {
            tokio::time::timeout(std::time::Duration::from_secs(5),async{
    loop{
     let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity a WHERE a.datname=current_database() AND $1=ANY(pg_blocking_pids(a.pid)))").bind(pid).fetch_one(&timed).await.unwrap();
     if waiting{break;}
     tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
   }).await.unwrap();
            sqlx::query("UPDATE plan_clock.instant SET at='2026-10-18T20:00:00Z'")
                .execute(&timed)
                .await
                .unwrap();
            blocker.commit().await.unwrap();
        };
        let (result, ()) = tokio::join!(call(&state, &auth, "POST", &url, request), release);
        assert_eq!(result.0, 409, "create={create}: {}", result.1);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycles")
            .fetch_one(&timed)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycle_requests")
            .fetch_one(&timed)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
    timed.close().await;
}

#[sqlx::test]
async fn check_in_scheduled_coverage_uses_actual_batch_and_freezes_across_rollover(pool: PgPool) {
    let timed = controlled_clock(&pool).await;
    // The plan fixture clock also drives calendar reads and deferred assignment triggers.
    sqlx::raw_sql("CREATE FUNCTION plan_clock.statement_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE AS 'SELECT at FROM plan_clock.instant';
        CREATE FUNCTION plan_clock.transaction_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE AS 'SELECT at FROM plan_clock.instant';
        UPDATE check_in_calendar SET enabled_day='2026-10-17';")
        .execute(&timed).await.unwrap();
    let (state, auth, list) = fixture(&timed, 3).await;
    sqlx::query("UPDATE users SET created_at='2026-10-16 00:00+08' WHERE id=$1")
        .bind(auth.subject)
        .execute(&timed)
        .await
        .unwrap();
    let (plan, _) = create_plan(&state, &auth, list, Some(2)).await;
    let root = "/api/v1/me/check-ins";
    let first = call(&state, &auth, "GET", root, Value::Null).await.1;
    assert_eq!(first["days"][0]["total"], 2, "{first}");
    let run = open(&state, &auth, &plan).await;
    answer_n(&state, &auth, &run, 2).await;
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-18T03:59:59+08:00'")
        .execute(&timed)
        .await
        .unwrap();
    let before = call(&state, &auth, "GET", root, Value::Null).await.1;
    assert_eq!(before["streak"], 1, "{before}");
    assert_eq!(before["business_day"], "2026-10-17");
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-18T04:00:00+08:00'")
        .execute(&timed)
        .await
        .unwrap();
    let after = call(&state, &auth, "GET", root, Value::Null).await.1;
    assert_eq!(after["days"][1]["total"], 1, "{after}");
    assert_eq!(after["days"][0]["status"], "completed");
    assert_eq!(after["streak"], 1);
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-21T04:00:00+08:00'")
        .execute(&timed)
        .await
        .unwrap();
    let late = call(&state, &auth, "GET", root, Value::Null).await.1;
    assert_eq!(late["streak"], 0, "{late}");
    assert_eq!(late["days"][3]["status"], "incomplete");
    let last = open(&state, &auth, &plan).await;
    answer_n(&state, &auth, &last, 1).await;
    sqlx::query("UPDATE plan_clock.instant SET at='2026-10-22T04:00:00+08:00'")
        .execute(&timed)
        .await
        .unwrap();
    let rest = call(&state, &auth, "GET", root, Value::Null).await.1;
    assert_eq!(rest["days"][5]["status"], "rest", "{rest}");
    assert_eq!(rest["completed_days"], 2);
    assert_eq!(rest["streak"], 1);
    timed.close().await;
}

#[sqlx::test]
async fn study_board_resumes_and_counts_today(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 3).await;
    let (plan, _) = create_plan(&state, &auth, list, Some(2)).await;
    let run = open(&state, &auth, &plan).await;
    let (status, body) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-overview",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["today"]["total"], 1);
    assert_eq!(body["featured"]["action"], "resume");
    assert_eq!(body["featured"]["run_id"], run["id"]);
    answer_n(&state, &auth, &run, 2).await;
    let (_, body) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-overview",
        Value::Null,
    )
    .await;
    assert_eq!(body["today"]["completed"], 1);
    assert!(body["featured"].is_null());
    let (_, page) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-tasks?source=personal&view=current",
        Value::Null,
    )
    .await;
    assert_eq!(page["items"][0]["action"], "record");
    assert_eq!(page["items"][0]["id"], plan["task"]["id"]);
}

#[sqlx::test]
async fn study_board_prioritizes_old_active_run_before_pagination(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let (first, _) = create_plan(&state, &auth, list, None).await;
    let active = open(&state, &auth, &first).await;
    for _ in 0..20 {
        create_plan(&state, &auth, list, None).await;
    }
    let (status, body) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-overview",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["featured"]["run_id"], active["id"]);
    assert_eq!(body["today"]["total"], 0);
    assert_eq!(body["upcoming_total"], 20);
    assert_eq!(body["upcoming"].as_array().unwrap().len(), 3);
    let (_, page) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-tasks?source=personal&view=pending&page=1&page_size=1",
        Value::Null,
    )
    .await;
    assert_eq!(page["pagination"]["total"], 21);
    assert_eq!(page["items"][0]["id"], first["task"]["id"]);
    let (status, _) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-tasks?page_size=0",
        Value::Null,
    )
    .await;
    assert_eq!(status, 400);
}

#[sqlx::test]
async fn study_board_skips_lower_ranked_direct_practice(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let (older, _) = create_plan(&state, &auth, list, None).await;
    let first = open(&state, &auth, &older).await;
    let (newer, _) = create_plan(&state, &auth, list, None).await;
    let second = open(&state, &auth, &newer).await;
    sqlx::query("UPDATE learning_tasks SET direct_practice_key=uuid_send(id) WHERE user_id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    // A writer touching a lower priority run must not stall the overview.
    let mut writer = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM learning_runs WHERE id=$1 FOR UPDATE")
        .bind(serde_json::from_value::<Uuid>(first["id"].clone()).unwrap())
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    let read = || {
        call(
            &state,
            &auth,
            "GET",
            "/api/v1/me/study-overview",
            Value::Null,
        )
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), read()).await;
    writer.rollback().await.unwrap();
    let (status, board) = result.expect("overview loaded an unnecessary direct run");
    assert_eq!(status, 200, "{board}");
    assert_eq!(board["featured"]["run_id"], second["id"]);
    assert_eq!(board["upcoming_total"], 0);
    answer_n(&state, &auth, &second, 2).await;
    let (_, board) = read().await;
    assert_eq!(board["featured"]["run_id"], first["id"]);
    let (_, page) = call(&state, &auth, "GET", "/api/v1/me/study-tasks", Value::Null).await;
    assert_eq!(page["pagination"]["total"], 0);
}

#[sqlx::test]
async fn study_board_rechecks_membership_after_readding_an_entry(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let (plan, _) = create_plan(&state, &auth, list, Some(2)).await;
    let board = || call(&state, &auth, "GET", "/api/v1/me/study-tasks", Value::Null);
    let (_, before) = board().await;
    assert_eq!(before["items"][0]["action"], "start");
    sqlx::query(
        "UPDATE wordlist_items SET learning_membership_id=gen_random_uuid() WHERE wordlist_id=$1",
    )
    .bind(list)
    .execute(&pool)
    .await
    .unwrap();
    let (status, page) = board().await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["items"][0]["id"], plan["task"]["id"]);
    assert_eq!(page["items"][0]["blocked"], true);
    assert_eq!(page["items"][0]["action"], "unavailable");
    let (_, overview) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/me/study-overview",
        Value::Null,
    )
    .await;
    assert!(overview["featured"].is_null());
}

#[sqlx::test]
async fn study_board_rechecks_owner_after_waiting_for_publication(pool: PgPool) {
    use crate::account_deletion_support::{apply, deadline, setup_bound};
    let timed = controlled_clock(&pool).await;
    let (owner_state, owner, list) = fixture(&timed, 2).await;
    let entry = list_entry(&timed, list).await;
    sqlx::query("UPDATE wordlists SET state='published' WHERE id=$1")
        .bind(list)
        .execute(&timed)
        .await
        .unwrap();
    let (state, auth) = setup_bound(&timed).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(auth.subject)
    .execute(&timed)
    .await
    .unwrap();
    create_plan(&state, &auth, list, None).await;
    let deletion = apply(&owner_state, &owner, "0").await;
    deadline(&timed, deletion.id, 1000).await;
    let mut blocker = timed.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM lexicon_next.entries WHERE id=$1 FOR UPDATE",
    )
    .bind(entry)
    .fetch_one(&mut *blocker)
    .await
    .unwrap();
    let release = async {
        tokio::time::timeout(std::time::Duration::from_secs(5),async {
            while !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))")
                .bind(pid).fetch_one(&timed).await.unwrap(){
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        sqlx::query("UPDATE plan_clock.instant SET at=at+interval '2 seconds'")
            .execute(&timed)
            .await
            .unwrap();
        blocker.commit().await.unwrap();
    };
    let ((status, page), ()) = tokio::join!(
        call(&state, &auth, "GET", "/api/v1/me/study-tasks", Value::Null),
        release
    );
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["items"][0]["action"], "unavailable", "{page}");
    timed.close().await;
}

#[sqlx::test]
async fn study_board_parallel_reads_share_the_locked_batch(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 3).await;
    let (plan, _) = create_plan(&state, &auth, list, Some(2)).await;
    let entry = list_entry(&pool, list).await;
    let mut blocker = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM lexicon_next.entries WHERE id=$1 FOR UPDATE",
    )
    .bind(entry)
    .fetch_one(&mut *blocker)
    .await
    .unwrap();
    // Start the list request, then pause it at its first async boundary
    // (authentication) until the overview is already reading the batch.
    let page = call(&state, &auth, "GET", "/api/v1/me/study-tasks", Value::Null);
    tokio::pin!(page);
    assert!(futures_util::poll!(&mut page).is_pending());
    let (resume, paused) = tokio::sync::oneshot::channel();
    let release = async {
        let waiting = || {
            sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid))",
        ).bind(pid).fetch_one(&pool)
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while waiting().await.unwrap() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        resume.send(()).unwrap();
        // Allow the second handler to reach the same batch while the writer holds the entry.
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let readers = waiting().await.unwrap();
        blocker.commit().await.unwrap();
        readers
    };
    let ((a, overview), (b, page), readers) = tokio::join!(
        call(
            &state,
            &auth,
            "GET",
            "/api/v1/me/study-overview",
            Value::Null
        ),
        async {
            paused.await.unwrap();
            page.await
        },
        release
    );
    assert_eq!((a.as_u16(), b.as_u16()), (200, 200));
    assert_eq!(overview["featured"]["id"], plan["task"]["id"]);
    assert_eq!(overview["featured"], page["items"][0]);
    assert_eq!(readers, 1);
}

#[sqlx::test]
async fn history_readers_share_account_and_return_cycle(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 1).await;
    let (plan, _) = create_plan(&state, &auth, list, None).await;
    let run = open(&state, &auth, &plan).await;
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR SHARE")
        .bind(auth.subject)
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let (status, history) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        call(&state, &auth, "GET", &path, Value::Null),
    )
    .await
    .expect("history should be able to run alongside another account read");
    assert_eq!(status, 200, "{history}");
    assert_eq!(history["items"][0]["run"]["id"], run["id"]);
    assert!(plan["current_cycle"]["id"].is_string());
    assert_eq!(history["items"][0]["cycle_id"], plan["current_cycle"]["id"]);
    reader.rollback().await.unwrap();
}
