use super::*;

const CAP: &str = "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,handwriting-v1,choice-en-to-zh-v1,unified-spelling-v1,mixed-follow-along-v1,multi-select-v1,translation-v1,wordlist-meanings-v1,adaptive-wordlist-v1,practice-display-v1,skill-practice-v1";

async fn list_for(f: &Fixture, ids: &[Uuid]) -> Uuid {
    let (code, data) = account_deletion_support::call(
        &f.state,
        &f.auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(ids),
    )
    .await;
    assert_eq!(code, 200, "{data}");
    serde_json::from_value(data["id"].clone()).unwrap()
}
async fn api(f: &Fixture, method: &str, url: &str, body: Value) -> Value {
    let (status, response) = call_with_capabilities(f, method, url, body, CAP).await;
    assert_eq!(status, 200, "{url}: {response}");
    response
}
async fn continue_phase(f: &Fixture, run: &Value) -> Value {
    let phase = run["phases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|phase| phase["state"] == "awaiting_summary")
        .unwrap();
    let (status, response) = call_with_capabilities(
        f,
        "POST",
        &format!(
            "/api/v1/me/learning-runs/{}/phases/{}/continue",
            run["id"].as_str().unwrap(),
            phase["id"].as_str().unwrap()
        ),
        Value::Null,
        &format!("{CAP},skill-text-v1"),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    response
}
fn config(id: Uuid) -> Value {
    json!({"task_type":"longterm","wordlist_ids":[id],"daily_question_count":null,"schedule":null,
 "practice_mode":"skill_v1","skill_config":{"entry":"wordlist","question_types":["single_choice"]}})
}
#[sqlx::test]
async fn skill_mixed_frozen_answers_and_legacy_isolation(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let id = list_for(&f, &f.entries).await;
    let mut input = config(id);
    let path = "/api/v1/me/learning-plans";
    let preview = api(&f, "POST", &format!("{path}/preview"), input.clone()).await;
    assert_eq!(preview["skill_preview"]["main_count"], 4, "{preview}");
    assert_eq!(
        preview["skill_preview"]["groups"].as_array().unwrap().len(),
        1,
        "{preview}"
    );
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("混合练习");
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = api(&f, "POST", path, input).await;
    let run = api(
        &f,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
    )
    .await;
    let url = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = api(&f, "GET", &url, Value::Null).await;
    let restored = api(&f, "GET", &url, Value::Null).await;
    assert_eq!(page["items"], restored["items"]);
    assert_eq!(page["items"][0]["skill_kind"], "single_choice");
    assert_eq!(page["items"][1]["skill_kind"], "single_choice");
    for q in page["items"].as_array().unwrap() {
        let answer = if let Some(opts) = q["meaning_choice"]["options"].as_array() {
            assert_eq!(opts.len(), 4);
            assert!(q["feedback"].is_null());
            opts[0]["option_id"].as_str().unwrap()
        } else {
            "wrong"
        };
        let result = api(
            &f,
            "POST",
            &learning_tasks_support::answer_path(&run),
            learning_tasks_support::answer_body(q, answer),
        )
        .await;
        if q["position"] == 0 {
            assert!(result["question"]["feedback"]["explanation"].is_null());
            let (status, _) = call_with_capabilities(
                &f,
                "GET",
                &format!("{url}/{}/choice-explanation", q["id"].as_str().unwrap()),
                Value::Null,
                CAP,
            )
            .await;
            assert_eq!(status, 403);
        }
    }
    let spent: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_skill_evidence")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(spent, 4);
}
#[sqlx::test]
async fn skill_level_gate_applies_to_all_kinds(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let bank = wordlists_support::next::published_entry_with_draft(
        &pool,
        "bank",
        &["银行", "河岸"],
        None,
        |doc| {
            doc["senses"][0]["level"] = json!("B2");
            doc["senses"][1]["depends_on_context"] = json!(true);
        },
    )
    .await;
    let id = list_for(&f, &[bank]).await;
    let p = api(&f, "POST", "/api/v1/me/learning-plans/preview", config(id)).await;
    assert_eq!(p["can_create"], false, "{p}");
    assert_eq!(p["skill_preview"]["main_count"], 0);
}

#[sqlx::test]
async fn skill_refresh_keeps_two_skills_for_one_sense(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let id = list_for(&f, &f.entries).await;
    let mut input = config(id);
    input["skill_config"]["entry"] = json!("plan");
    let path = "/api/v1/me/learning-plans";
    let p = api(&f, "POST", &format!("{path}/preview"), input.clone()).await;
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("按能力更新");
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    let plan = api(&f, "POST", path, input).await;
    let board = api(&f, "GET", "/api/v1/me/study-overview", Value::Null).await;
    assert_eq!(board["featured"]["unit"], "skill", "{board}");
    assert_eq!(board["featured"]["total"], 4);
    let url = format!("{path}/{}/cycles", plan["task"]["id"].as_str().unwrap());
    let mut req = json!({"operation":"refresh_sources","after_cycle_id":plan["current_cycle"]["id"],"expected_revision":1});
    let shown = api(&f, "POST", &format!("{url}/preview"), req.clone()).await;
    assert_eq!(shown["source_refresh"]["refreshed_count"], 4);
    req["preview_fingerprint"] = shown["preview"]["preview_fingerprint"].clone();
    req["idempotency_key"] = json!(Uuid::now_v7());
    api(&f, "POST", &url, req).await;
    let counts:Vec<(String,i64)>=sqlx::query_as("SELECT g.skill,count(*) FROM learning_skill_goals g JOIN learning_cycle_units u ON u.id=g.unit_id WHERE (u.answer_snapshot->'choice' IS NOT NULL)=(g.skill='single_choice') GROUP BY g.skill ORDER BY g.skill").fetch_all(&pool).await.unwrap();
    assert_eq!(counts, vec![("single_choice".into(), 4)]);
}

#[sqlx::test]
async fn skill_identical_options_do_not_create_daily_busywork(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let mut input = config(f.list);
    input["skill_config"]["entry"] = json!("plan");
    input["skill_config"]["question_types"] = json!(["single_choice"]);
    let path = "/api/v1/me/learning-plans";
    let p = api(&f, "POST", &format!("{path}/preview"), input.clone()).await;
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("题面轮换");
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    let plan = api(&f, "POST", path, input).await;
    let url = format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap());
    for i in 0..2 {
        if i > 0 {
            sqlx::query("UPDATE learning_cycle_units SET practice_last_day=practice_last_day-1,practice_last_success_day=practice_last_success_day-1,practice_next_day=practice_next_day-1").execute(&pool).await.unwrap();
        }
        let run = api(&f, "POST", &url, learning_tasks_support::start_body(None)).await;
        let qs = api(
            &f,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        let q = &qs["items"][0];
        let apple = q["meaning_choice"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["definition"] == "苹果")
            .unwrap();
        let answer = learning_tasks_support::answer_body(q, apple["option_id"].as_str().unwrap());
        let receipt = api(
            &f,
            "POST",
            &learning_tasks_support::answer_path(&run),
            answer,
        )
        .await;
        assert_eq!(
            receipt["run"]["skill_progress"]["independent_correct"],
            if i == 0 { 1 } else { 0 }
        );
        continue_phase(&f, &receipt["run"]).await;
    }
    let state: (i16, Option<chrono::NaiveDate>) =
        sqlx::query_as("SELECT practice_success_days,practice_next_day FROM learning_cycle_units")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, (1, None));
}

#[sqlx::test]
async fn skill_explicit_empty_selection_does_not_become_all(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let mut item = super::list_meanings::selected_item(&pool, f.entries[0]).await;
    item["meaning_selection"]["definition_ids"] = json!([]);
    let list = api(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        json!({"name":"空选范围","items":[item],"idempotency_key":Uuid::now_v7()}),
    )
    .await;
    let id: Uuid = serde_json::from_value(list["id"].clone()).unwrap();
    let p = api(&f, "POST", "/api/v1/me/learning-plans/preview", config(id)).await;
    assert_eq!(p["skill_preview"]["goal_count"], 0);
    assert_eq!(p["can_create"], false);
    let normal = api(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        config(f.list),
    )
    .await;
    assert_eq!(normal["skill_preview"]["goal_count"], 1);
}

#[sqlx::test]
async fn skill_selected_spelling_uses_the_longer_clue_across_lists(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let extra = Uuid::now_v7();
    let entry = wordlists_support::next::published_entry_with_draft(
        &pool,
        "bank",
        &["河岸"],
        None,
        |doc| {
            let mut d = doc["senses"][0]["definitions"][0].clone();
            d["id"] = json!(extra);
            d["text"] = json!("河流两边高出水面的地方");
            doc["senses"][0]["definitions"]
                .as_array_mut()
                .unwrap()
                .push(d);
        },
    )
    .await;
    let mut item = super::list_meanings::selected_item(&pool, entry).await;
    let mut lists = vec![];
    for ids in [json!([]), json!([extra])] {
        item["meaning_selection"]["definition_ids"] = ids;
        let added = api(
            &f,
            "POST",
            "/api/v1/me/wordlists",
            json!({"name":"指定释义","idempotency_key":Uuid::now_v7(),"items":[item]}),
        )
        .await;
        lists.push(added["id"].clone());
    }
    let path = "/api/v1/me/learning-plans";
    let mut input = json!({"task_type":"longterm","wordlist_ids":lists,"daily_question_count":null,"schedule":null,"practice_mode":"skill_v1","skill_config":{"entry":"plan","question_types":["spelling"]}});
    let p = api(&f, "POST", &format!("{path}/preview"), input.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 1);
    input["name"] = json!("指定释义");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    let plan = api(&f, "POST", path, input).await;
    let run = api(
        &f,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
    )
    .await;
    let page = api(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(
        page["items"][0]["prompt"]["definition"],
        "河流两边高出水面的地方"
    );
}

#[path = "skills/choices.rs"]
mod choices;
