use super::*;

async fn api(f: &Fixture, method: &str, path: &str, body: Value) -> Value {
    let (code, value) =
        call_with_capabilities(f, method, path, body, &format!("{CAP},skill-text-v1")).await;
    assert_eq!(code, 200, "{path}: {value}");
    value
}

const EXAMPLE: &str = "I saved money in a bank.";

async fn bank(f: &Fixture, pool: &PgPool) -> Uuid {
    let actor = wordlists_support::admin(pool).await;
    let sentence = Uuid::now_v7();
    wordlists_support::next::command(
        &f.state,
        actor,
        "POST",
        "/sentences",
        json!({
            "id":sentence,"target_language":"en","target_locale":"en-GB","medium_locale":"zh-Hans",
            "variant":{"id":Uuid::now_v7(),"locale":"en-GB","level":"A1",
                "content":{"version":2,"text":EXAMPLE,"annotations":[]},
                "translations":[{"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency",
                    "content":{"version":2,"text":"我把钱存进了银行。","annotations":[]}}],
                "metadata":{"register_ids":[],"domain_ids":[],"sources":[]}}
        }),
    )
    .await;
    let entry = wordlists_support::next::published_entry_with_draft(
        pool,
        "bank",
        &["银行", "河岸"],
        None,
        |d| {
            d["senses"][0]["sentence_ids"] = json!([sentence]);
            d["senses"][0]["depends_on_context"] = json!(true);
        },
    )
    .await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
       SELECT id,'bank','bank','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([{"glosses":["a financial institution"],"translations":[{"code":"zh","word":"银行"}]},
                   {"glosses":["the side of a river"],"translations":[{"code":"zh","word":"河岸"}]}])).execute(pool).await.unwrap();
    entry
}

async fn start(f: &Fixture, list: Value, kind: &str) -> Value {
    let mut body = config(serde_json::from_value(list).unwrap());
    body["skill_config"]["question_types"] = json!([kind]);
    let path = "/api/v1/me/learning-plans";
    let p = api(f, "POST", &format!("{path}/preview"), body.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 1, "{p}");
    body["name"] = json!("词义辨析");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p["preview_fingerprint"].clone();
    let plan = api(f, "POST", path, body).await;
    api(
        f,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
    )
    .await
}

async fn question(f: &Fixture, run: &Value) -> Value {
    let url = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = api(f, "GET", &url, Value::Null).await;
    page["items"][0].clone()
}

#[sqlx::test]
async fn skill_bank_sentence_has_one_answer(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let entry = bank(&f, &pool).await;
    let list = list_for(&f, &[entry]).await;
    // A custom neighbour must never enter the platform question's options.
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,1)")
        .bind(list).bind(json!({"word":"moon","definition":"月亮"})).execute(&pool).await.unwrap();
    let run = start(&f, json!(list), "single_choice").await;
    let q = question(&f, &run).await;
    assert_eq!(q, question(&f, &run).await);
    let choice = &q["meaning_choice"];
    assert_eq!(
        choice["usage"],
        json!({"text":EXAMPLE,"highlight_start":19,"highlight_end":23,"is_sentence":true})
    );
    let options = choice["options"].as_array().unwrap();
    assert_eq!(options.len(), 4);
    assert!(options.iter().all(|o| o["definition"] != "月亮"));
    assert!(options.iter().any(|o| o["definition"] == "河岸"));
    let correct: Vec<_> = options
        .iter()
        .filter(|o| o["definition"] == "银行")
        .collect();
    assert_eq!(correct.len(), 1);
    let result = api(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(&q, correct[0]["option_id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(result["is_correct"], true);
    super::continue_phase(&f, &result["run"]).await;
    let explanation = api(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions/{}/choice-explanation",
            run["id"].as_str().unwrap(),
            q["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(explanation["example"]["text"], EXAMPLE);
    assert_eq!(explanation["example"]["translation"], "我把钱存进了银行。");
}

#[sqlx::test]
async fn skill_list_does_not_turn_other_senses_into_wrong(pool: PgPool) {
    let (mut f, _, _, body) = super::super::list_meanings::example(&pool).await;
    f.state.learning_skills_enabled = true;
    let list = api(&f, "POST", "/api/v1/me/wordlists", body).await;
    let run = start(&f, list["id"].clone(), "multi_select").await;
    let q = question(&f, &run).await;
    let multi = &q["multi_select"];
    assert_eq!(multi["list_scoped"], true);
    let options = multi["options"].as_array().unwrap();
    assert_eq!(options.len(), 4);
    assert!(options.iter().all(|o| o["definition"] != "储备"));
    let selected: Vec<_> = options
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("银行" | "河岸")))
        .map(|o| &o["option_id"])
        .collect();
    assert_eq!(selected.len(), 2);
    let receipt=api(&f,"POST",&learning_tasks_support::answer_path(&run),
      json!({"question_id":q["id"],"idempotency_key":Uuid::now_v7(),"selected_option_ids":selected})).await;
    assert_eq!(receipt["is_correct"], true);
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT goal_key FROM learning_skill_recognition WHERE days=1 AND NOT failed",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(keys.len(), 2);
    assert!(
        keys.iter()
            .all(|k| k.ends_with(&format!(":list:{}", list["id"].as_str().unwrap())))
    );
}

#[sqlx::test]
async fn skill_multiselect_accepts_equivalent_structure_bindings(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let list = super::super::structured_cricket_list(&pool, &f).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(serde_json::from_value::<Uuid>(list.clone()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::republish(&pool, entry, |draft| {
        let mut other = draft["grammar_structures"][0].clone();
        other["id"] = json!(Uuid::now_v7());
        other["variants"][0]["id"] = json!(Uuid::now_v7());
        for definition in draft["senses"][1]["definitions"].as_array_mut().unwrap() {
            definition["grammar_structure_id"] = other["id"].clone();
        }
        draft["grammar_structures"]
            .as_array_mut()
            .unwrap()
            .push(other);
    })
    .await;

    let run = start(&f, list, "multi_select").await;
    let q = question(&f, &run).await;
    let selected: Vec<_> = q["multi_select"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀")))
        .map(|o| &o["option_id"])
        .collect();
    assert_eq!(selected.len(), 2);
    let receipt = api(&f, "POST", &learning_tasks_support::answer_path(&run),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":selected})).await;
    assert_eq!(receipt["is_correct"], true);
    super::continue_phase(&f, &receipt["run"]).await;
}

#[sqlx::test]
async fn skill_four_true_senses_do_not_truncate(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let list = super::super::structured_cricket_list(&pool, &f).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='cricket'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let mut body = config(serde_json::from_value(list).unwrap());
    body["skill_config"]["question_types"] = json!(["multi_select"]);
    let preview = "/api/v1/me/learning-plans/preview";
    let good = api(&f, "POST", preview, body.clone()).await;
    assert_eq!(good["skill_preview"]["main_count"], 1, "{good}");
    wordlists_support::next::republish(&pool, entry, |d| {
        d["senses"][1]["level"] = json!("B1");
    })
    .await;
    let high = api(&f, "POST", preview, body.clone()).await;
    assert_eq!(high["skill_preview"]["main_count"], 0, "{high}");
    wordlists_support::next::republish(&pool, entry, |d| {
        d["senses"][1]["level"] = json!("A1");
        for (label, en) in [("矮凳", "a low stool"), ("响板", "a type of clapper")] {
            let mut other = d["senses"][0].clone();
            other["id"] = json!(Uuid::now_v7());
            other["definitions"][0]["id"] = json!(Uuid::now_v7());
            other["definitions"][0]["text"] = json!(label);
            other["definitions"][1]["id"] = json!(Uuid::now_v7());
            other["definitions"][1]["text"] = json!(en);
            other["equivalents"][0]["id"] = json!(Uuid::now_v7());
            other["equivalents"][0]["text"] = json!(label);
            d["senses"].as_array_mut().unwrap().push(other);
        }
    })
    .await;
    let four = api(&f, "POST", preview, body).await;
    assert_eq!(four["skill_preview"]["main_count"], 0, "{four}");
}

#[sqlx::test]
async fn skill_multiselect_tracks_missing_sense_only(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let list = super::super::structured_cricket_list(&pool, &f).await;
    let run = start(&f, list.clone(), "multi_select").await;
    let q = question(&f, &run).await;
    assert_eq!(q, question(&f, &run).await);
    assert_eq!(q["multi_select"]["text"], "cricket");
    assert!(q["multi_select"]["list_scoped"].is_null());
    let options = q["multi_select"]["options"].as_array().unwrap();
    assert_eq!(options.len(), 4);
    let selected = &options.iter().find(|o| o["definition"] == "板球").unwrap()["option_id"];
    let receipt=api(&f,"POST",&learning_tasks_support::answer_path(&run),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":[selected]})).await;
    assert_eq!(receipt["is_correct"], false);
    let states:Vec<(String,i16,bool)>=sqlx::query_as(
        "SELECT o->>'definition',r.days,r.failed FROM learning_questions q
         CROSS JOIN LATERAL jsonb_array_elements(q.answer_snapshot#>'{multi_select,options}') o
         JOIN learning_skill_recognition r ON r.cycle_id=q.cycle_id
            AND r.goal_key=concat_ws(':',o#>>'{source,entry_id}',o#>>'{source,pos_id}',o#>>'{source,sense_id}')
         WHERE q.id=$1 ORDER BY r.failed"
    ).bind(serde_json::from_value::<Uuid>(q["id"].clone()).unwrap()).fetch_all(&pool).await.unwrap();
    assert_eq!(
        states,
        vec![("板球".into(), 0, false), ("蟋蟀".into(), 0, true)]
    );
    let evidence: (Vec<String>, Vec<Uuid>) =
        sqlx::query_as("SELECT missed,confused FROM learning_skill_evidence")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(evidence.0.len(), 1);
    assert!(evidence.1.is_empty());
    let missing: String =
        sqlx::query_scalar("SELECT goal_key FROM learning_skill_recognition WHERE failed")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(evidence.0, [missing]);
    let path = format!(
        "/api/v1/me/wordlists/{}/learning-progress",
        list.as_str().unwrap()
    );
    let progress = api(&f, "GET", &path, Value::Null).await;
    let units = progress["items"][0]["units"].as_array().unwrap();
    assert_eq!(units.len(), 2);
    for (definition, status) in [("板球", "learning"), ("蟋蟀", "weak")] {
        let item = units
            .iter()
            .find(|u| u["definition"] == definition)
            .unwrap();
        assert_eq!(item["results"][0]["skill_status"], status, "{progress}");
    }
    assert_eq!(
        units
            .iter()
            .filter(|u| u["results"][0]["shared_attempts"] == 1)
            .count(),
        1
    );
    let old = super::api(&f, "GET", &path, Value::Null).await;
    assert!(!old.to_string().contains("shared_attempts"));
    assert_eq!(
        old["items"][0]["units"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| !u["results"].as_array().unwrap().is_empty())
            .count(),
        1
    );
    // If the first sense is retired, the remaining one must own the attempt.
    let entry: Uuid = serde_json::from_value(progress["items"][0]["item_id"].clone()).unwrap();
    let primary:Uuid=sqlx::query_scalar("SELECT split_part(recognition_keys[1],':',3)::uuid FROM learning_skill_goals WHERE skill='multi_select'").fetch_one(&pool).await.unwrap();
    wordlists_support::next::republish(&pool, entry, |d| {
        d["senses"]
            .as_array_mut()
            .unwrap()
            .retain(|s| s["id"] != json!(primary));
    })
    .await;
    let updated = api(&f, "GET", &path, Value::Null).await;
    let remaining = updated["items"][0]["units"].as_array().unwrap();
    assert_eq!(remaining.len(), 1, "{updated}");
    let result = &remaining[0]["results"][0];
    assert_eq!(result["answered"], 1, "{updated}");
    assert!(result.get("shared_attempts").is_none(), "{updated}");
}

#[sqlx::test]
async fn skill_sentence_requires_three_independent_distractors(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let entry = bank(&f, &pool).await;
    let mut body = config(list_for(&f, &[entry]).await);
    body["skill_config"]["question_types"] = json!(["single_choice"]);
    let preview = "/api/v1/me/learning-plans/preview";
    for peer in &f.entries[2..] {
        wordlists_support::next::set_archived(&pool, *peer, true).await;
    }
    let enough = api(&f, "POST", preview, body.clone()).await;
    assert_eq!(enough["skill_preview"]["main_count"], 1, "{enough}");
    wordlists_support::next::republish(&pool, entry, |d| {
        d["senses"][1]["definitions"][0]["text"] = json!("商业银行");
    })
    .await;
    let duplicate = api(&f, "POST", preview, body.clone()).await;
    assert_eq!(duplicate["skill_preview"]["main_count"], 0, "{duplicate}");
    wordlists_support::next::republish(&pool, entry, |d| {
        d["senses"][1]["definitions"][0]["text"] = json!("河岸");
        d["senses"][1]["level"] = json!("B2");
    })
    .await;
    let high = api(&f, "POST", preview, body.clone()).await;
    assert_eq!(high["skill_preview"]["main_count"], 0, "{high}");
    wordlists_support::next::republish(&pool, entry, |d| {
        d["senses"][1]["level"] = json!("A1");
        d["senses"][0]["sentence_ids"] = json!([]);
    })
    .await;
    let no_context = api(&f, "POST", preview, body).await;
    assert_eq!(no_context["skill_preview"]["main_count"], 0, "{no_context}");
}

#[sqlx::test]
async fn skill_extra_selection_records_confusion_without_failing_any_sense(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let list = super::super::structured_cricket_list(&pool, &f).await;
    let run = start(&f, list, "multi_select").await;
    let q = question(&f, &run).await;
    let options = q["multi_select"]["options"].as_array().unwrap();
    let correct = |o: &&Value| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀"));
    let mut selected: Vec<_> = options
        .iter()
        .filter(correct)
        .map(|o| &o["option_id"])
        .collect();
    let extra = options.iter().find(|o| !correct(o)).unwrap();
    selected.push(&extra["option_id"]);
    let receipt=api(&f,"POST",&learning_tasks_support::answer_path(&run),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":selected})).await;
    assert_eq!(receipt["is_correct"], false);
    let (missed, confused, definition): (Vec<String>, Vec<Uuid>, Uuid) = sqlx::query_as(
        "SELECT e.missed,e.confused,(o#>>'{source,definition_id}')::uuid
         FROM learning_skill_evidence e JOIN learning_answers a ON a.id=e.answer_id
         JOIN learning_questions q ON q.id=a.question_id
         CROSS JOIN LATERAL jsonb_array_elements(q.answer_snapshot#>'{multi_select,options}') o
         WHERE o->>'option_id'=$1",
    )
    .bind(extra["option_id"].as_str().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(missed.is_empty());
    assert_eq!(confused, [definition]);
    let states: Vec<(i16, bool)> =
        sqlx::query_as("SELECT days,failed FROM learning_skill_recognition")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(states, [(0, false), (0, false)]);
}

#[sqlx::test]
async fn skill_refresh_resumes_exhausted_multiselect(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_skills_enabled = true;
    let list = super::super::structured_cricket_list(&pool, &f).await;
    let run = start(&f, list, "multi_select").await;
    let q = question(&f, &run).await;
    let selected: Vec<_> = q["multi_select"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀")))
        .map(|o| &o["option_id"])
        .collect();
    let receipt = api(&f, "POST", &learning_tasks_support::answer_path(&run),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":selected})).await;
    assert_eq!(receipt["is_correct"], true);
    super::continue_phase(&f, &receipt["run"]).await;
    // Simulate the pause after all previously issued combinations were exhausted.
    sqlx::query("UPDATE learning_cycle_units SET practice_next_day=NULL WHERE covered_answer_id IS NOT NULL").execute(&pool).await.unwrap();
    sqlx::query("UPDATE learning_skill_recognition SET next_day=NULL")
        .execute(&pool)
        .await
        .unwrap();
    let path = format!(
        "/api/v1/me/learning-plans/{}",
        run["task_id"].as_str().unwrap()
    );
    let paused = api(&f, "GET", &path, Value::Null).await;
    assert_eq!(paused["can_start"], false);
    bank(&f, &pool).await;
    let mut req = json!({"operation":"refresh_sources","after_cycle_id":paused["current_cycle"]["id"],"expected_revision":1});
    let shown = api(&f, "POST", &format!("{path}/cycles/preview"), req.clone()).await;
    assert_eq!(shown["source_refresh"]["refreshed_count"], 1, "{shown}");
    req["preview_fingerprint"] = shown["preview"]["preview_fingerprint"].clone();
    req["idempotency_key"] = json!(Uuid::now_v7());
    api(&f, "POST", &format!("{path}/cycles"), req).await;
    let resumed = api(&f, "GET", &path, Value::Null).await;
    assert_eq!(resumed["can_start"], true, "{resumed}");
    assert_eq!(resumed["today_available_count"], 1);
    let days: Vec<i16> = sqlx::query_scalar("SELECT days FROM learning_skill_recognition")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(days, [1, 1]);
}
