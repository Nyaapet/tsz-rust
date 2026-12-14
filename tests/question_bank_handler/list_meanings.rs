use super::*;
use wordlists_support::next::published_entry_in;

async fn example(pool: &PgPool) -> (Fixture, Uuid, Vec<Uuid>, Value) {
    let f = fixture(pool).await;
    let target =
        published_entry_in(&f.state, "bank", &["银行", "河岸", "储备"], None, |_| {}).await;
    let (version, snapshot):(Uuid,Value)=sqlx::query_as("SELECT publication_id,snapshot FROM learning_source.current_publications WHERE entry_id=$1")
        .bind(target).fetch_one(pool).await.unwrap();
    let ids: Vec<Uuid> = snapshot["meanings"]["pos"][0]["senses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            serde_json::from_value(
                s["definitions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|d| d["definition_mode"] == "zh_definition")
                    .unwrap()["id"]
                    .clone(),
            )
            .unwrap()
        })
        .collect();
    let raw = json!([{"glosses":["a financial institution"],"translations":[{"code":"zh","word":"银行"}]},
                   {"glosses":["the side of a river"],"translations":[{"code":"zh","word":"河岸"}]},
                   {"glosses":["a reserve of something"],"translations":[{"code":"zh","word":"储备"}]}]);
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
       SELECT id,'bank','bank','noun',$1,'test-bank' FROM dictionary.datasets WHERE status='active'")
        .bind(raw).execute(pool).await.unwrap();
    let body = json!({"name":"我勾选的释义","idempotency_key":Uuid::now_v7(),
        "items":[{"entry_id":target,"private_note":"private","meaning_selection":{"publication_id":version,"definition_ids":[ids[0],ids[1]]}},
                 {"entry_id":f.entries[0],"private_note":""},{"entry_id":f.entries[1],"private_note":""}]});
    (f, target, ids, body)
}

async fn edit(f: &Fixture, id: &Value) -> Value {
    let token = f
        .state
        .token_manager
        .generate_with_version(f.auth.subject, "student", 0)
        .unwrap();
    let response = tsz_rust::router(f.state.clone())
        .oneshot(
            Request::get(format!(
                "/api/v1/me/wordlists/{}/edit",
                id.as_str().unwrap()
            ))
            .header("Authorization", format!("Bearer {token}"))
            .header("X-TSZ-Wordlist-Custom-Items", "v1")
            .header("X-TSZ-Wordlist-Meanings", "v1")
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[sqlx::test]
async fn selected_definitions_are_persisted_and_are_the_exact_answer(pool: PgPool) {
    let (f, entry, ids, body) = example(&pool).await;
    let (code, list) = call(&f, "POST", "/api/v1/me/wordlists", body.clone()).await;
    assert_eq!(code, 200, "{list}");
    let id = &list["id"];
    assert_eq!(
        call(&f, "POST", "/api/v1/me/wordlists", body.clone())
            .await
            .1["id"],
        *id
    );
    let original = edit(&f, id).await;
    assert_eq!(
        original["items"][0]["meaning_selection"],
        body["items"][0]["meaning_selection"]
    );
    let input = json!({"task_type":"longterm","wordlist_ids":[id],"question_type":"multi_select_en_to_zh","choice_policy":"strict_tiered_v1"});
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(preview["eligible_count"], 2, "{preview}");
    let mut plan = input.clone();
    plan["name"] = json!("词表配对");
    plan["idempotency_key"] = json!(Uuid::now_v7());
    plan["accept_partial_choice"] = json!(true);
    plan["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let created = structured_request(&f, "POST", "/api/v1/me/learning-plans", plan).await;
    let run = structured_request(
        &f,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/runs",
            created["task"]["id"].as_str().unwrap()
        ),
        learning_tasks_support::start_body(None),
    )
    .await;
    let page_path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let old = STRUCTURED_CAPS.replace(",wordlist-meanings-v1", "");
    let (code, _) = call_with_capabilities(&f, "GET", &page_path, Value::Null, &old).await;
    assert_eq!(code, 409);
    let page = structured_request(&f, "GET", &page_path, Value::Null).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let q = &page["items"][0];
    let mc = &q["multi_select"];
    assert_eq!(mc["text"], "bank");
    assert_eq!(mc["list_scoped"], true);
    let options = mc["options"].as_array().unwrap();
    let mut labels: Vec<_> = options
        .iter()
        .map(|o| o["definition"].as_str().unwrap())
        .collect();
    labels.sort_unstable();
    assert_eq!(labels, ["河岸", "苹果", "银行", "香蕉"]);
    let chosen: Vec<_> = options
        .iter()
        .filter(|o| o["definition"] == "河岸" || o["definition"] == "银行")
        .map(|o| o["option_id"].clone())
        .collect();
    let path = format!("/api/v1/me/wordlists/{}", id.as_str().unwrap());
    let legacy = json!({"expected_revision":1,"content":{"name":"保留","entry_ids":[entry,f.entries[1],f.entries[0]]},"note_updates":[]});
    let (status, saved) = call(&f, "PUT", &path, legacy).await;
    assert_eq!(status, 200, "{saved}");
    let mut latest = edit(&f, id).await;
    assert_eq!(
        latest["items"][0]["meaning_selection"],
        body["items"][0]["meaning_selection"]
    );
    latest["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[2]]);
    let update = json!({"expected_revision":saved["revision"],"content":{"name":"单义","items":latest["items"]},"note_updates":[]});
    assert_eq!(call(&f, "PUT", &path, update).await.0, 200);
    assert_eq!(
        edit(&f, id).await["items"][0]["meaning_selection"]["definition_ids"],
        json!([ids[2]])
    );
    let current = structured_request(&f, "POST", "/api/v1/me/learning-plans/preview", input).await;
    assert_eq!(current["eligible_count"], 0);
    let answer = json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":chosen});
    let result = structured_request(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        answer,
    )
    .await;
    assert_eq!(result["is_correct"], true);
    assert_eq!(
        structured_request(&f, "GET", &page_path, Value::Null).await["items"][0]["feedback"]["is_correct"],
        true
    );
}

#[sqlx::test]
async fn reject_foreign_repeated_custom_or_stale_meanings(pool: PgPool) {
    let (f, _, ids, body) = example(&pool).await;
    for set in [json!([ids[0], ids[0]]), json!([ids[0], Uuid::now_v7()])] {
        let mut invalid = body.clone();
        invalid["items"][0]["meaning_selection"]["definition_ids"] = set;
        assert_eq!(
            call(&f, "POST", "/api/v1/me/wordlists", invalid).await.0,
            400
        );
    }
    let mut invalid = body.clone();
    invalid["items"][0]["meaning_selection"]["publication_id"] = json!(Uuid::now_v7());
    assert_eq!(
        call(&f, "POST", "/api/v1/me/wordlists", invalid.clone())
            .await
            .0,
        409
    );
    invalid["items"][0] = json!({"item_id":Uuid::now_v7(),"custom_word":{"word":"test","definition":"测试"},"meaning_selection":body["items"][0]["meaning_selection"],"private_note":""});
    assert_eq!(
        call(&f, "POST", "/api/v1/me/wordlists", invalid).await.0,
        400
    );
}

async fn practice(f: &Fixture, id: &Value, kind: &str) -> (Value, Value) {
    let mut spec = json!({"task_type":"longterm","wordlist_ids":[id],"question_type":kind,"choice_policy":"strict_tiered_v1"});
    let preview =
        structured_request(f, "POST", "/api/v1/me/learning-plans/preview", spec.clone()).await;
    assert!(preview["can_create"] == true, "{preview}");
    spec["idempotency_key"] = json!(Uuid::now_v7());
    spec["accept_partial_choice"] = json!(true);
    spec["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    spec["name"] = json!(Uuid::now_v7());
    let plan = structured_request(f, "POST", "/api/v1/me/learning-plans", spec).await;
    let leaked:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM learning_cycle_units WHERE cycle_id=$1 AND (
            (answer_snapshot#>>'{multi_select,list_scoped}'='true' AND answer_snapshot @? '$.multi_select.options[*] ? (@.correct == false)')
            OR (answer_snapshot#>>'{choice,strategy_version}'='list_meanings_v1' AND
               (jsonb_array_length(answer_snapshot#>'{choice,options}')>0 OR jsonb_array_length(answer_snapshot#>'{choice,content,options}')>0))))")
        .bind(serde_json::from_value::<Uuid>(plan["current_cycle"]["id"].clone()).unwrap()).fetch_one(&f.state.pool).await.unwrap();
    assert!(
        !leaked,
        "wordlists and cycles carry goals, only issued attempts can freeze distractors"
    );
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let body = learning_tasks_support::start_body(None);
    let run = structured_request(f, "POST", &path, body.clone()).await;
    assert_eq!(
        structured_request(f, "POST", &path, body).await["id"],
        run["id"]
    );
    let page = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let first = structured_request(f, "GET", &page, Value::Null).await;
    assert_eq!(
        first,
        structured_request(f, "GET", &page, Value::Null).await
    );
    (run, first)
}

#[sqlx::test]
async fn single_and_multi_recompute_content_but_reloading_does_not(pool: PgPool) {
    let (f, _, _, mut body) = example(&pool).await;
    for entry in &f.entries[2..] {
        body["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"entry_id":entry,"private_note":""}));
    }
    let (code, list) = call(&f, "POST", "/api/v1/me/wordlists", body).await;
    assert_eq!(code, 200, "{list}");
    for (kind, field) in [
        ("multi_select_en_to_zh", "multi_select"),
        ("choice_en_to_zh", "meaning_choice"),
    ] {
        let mut sets = std::collections::HashSet::new();
        for attempt in 0..16 {
            let (run, page) = practice(&f, &list["id"], kind).await;
            let q = page["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|q| q[field]["text"] == "bank" || q[field]["spelling"] == "bank")
                .unwrap();
            assert!(q["feedback"].is_null());
            let options = q[field]["options"].as_array().unwrap();
            assert_eq!(options.len(), 4);
            let mut right = Vec::new();
            let mut wrong = Vec::new();
            let mut bad = Vec::new();
            for option in options {
                let text = option["definition"].as_str().unwrap();
                match text {
                    "银行" | "河岸" => right.push(option["option_id"].clone()),
                    "苹果" | "香蕉" | "橙子" | "番茄" => {
                        wrong.push(text.to_string());
                        bad.push(option["option_id"].clone());
                    }
                    _ => panic!("hidden meaning or unapproved distractor {text}"),
                }
            }
            wrong.sort();
            sets.insert(wrong);
            let input = if field == "multi_select" {
                assert_eq!(right.len(), 2);
                match attempt {
                    1 => {
                        right.pop();
                    }
                    2 => right.push(bad[0].clone()),
                    3 => right = bad,
                    _ => right.reverse(),
                }
                json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":right})
            } else {
                assert_eq!(right.len(), 1);
                learning_tasks_support::answer_body(
                    q,
                    if (1..=3).contains(&attempt) {
                        bad[0].as_str().unwrap()
                    } else {
                        right[0].as_str().unwrap()
                    },
                )
            };
            let path = learning_tasks_support::answer_path(&run);
            let result = structured_request(&f, "POST", &path, input.clone()).await;
            assert_eq!(result["is_correct"], !(1..=3).contains(&attempt));
            assert_eq!(
                structured_request(&f, "POST", &path, input).await["id"],
                result["id"]
            );
            if attempt >= 3 && sets.len() > 1 {
                break;
            }
        }
        assert!(sets.len() > 1, "only reshuffled the same choices: {sets:?}");
    }
}

#[sqlx::test]
async fn only_queue_wordlist_suggestions_on_verified_shortage(pool: PgPool) {
    let (mut f, _, ids, mut body) = example(&pool).await;
    let app=axum::Router::new()
        .route("/v2/learning/multiselect/expand",axum::routing::post(|axum::Json(body):axum::Json<Value>|async move{
            assert_eq!(body["scope"],"wordlist");
            assert_eq!(body["word"],"bank");
            assert_eq!(body["positives"][0]["definition"],"银行");
            assert!(body["other_meanings"].as_array().unwrap().contains(&json!("储备")));
            axum::Json(json!({"queries":[{"positive_id":"P01","terms":[{"en":"apple","zh":"苹果"},{"en":"banana","zh":"香蕉"},{"en":"not_a_publication","zh":"虚构建议"}]}]}))
        }))
        .route("/v2/learning/multiselect/review",axum::routing::post(|axum::Json(body):axum::Json<Value>|async move{
            assert_eq!(body["scope"],"wordlist");
            let reviews:Vec<_>=body["candidates"].as_array().unwrap().iter().map(|o|{
                assert_ne!(o["definition"],"虚构建议");
                json!({"id":o["id"],"verdict":"eligible","checks":[{"positive_id":"P01","verdict":"distinct"}]})
            }).collect();
            axum::Json(json!({"pause":false,"reviews":reviews}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let agent = std::sync::Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: url,
        outbound_token: "isolated-agent-token-with-32-characters".into(),
        client: reqwest::Client::new(),
    });
    f.state.vocabulary_agent = Some(agent.clone());
    f.state.multiselect_review_enabled = true;
    body["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[0]]);
    let (code, list) = call(&f, "POST", "/api/v1/me/wordlists", body).await;
    assert_eq!(code, 200, "{list}");
    let spec = json!({"task_type":"longterm","wordlist_ids":[list["id"]],"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"});
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        spec.clone(),
    )
    .await;
    assert!(preview["eligible_count"].as_i64().unwrap() > 0);
    let query =
        "SELECT context FROM learning_source.multiselect_review_jobs WHERE context->>'word'='bank'";
    assert!(
        sqlx::query_scalar::<_, Value>(query)
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    // Both outsiders lose their semantic evidence; no unverified substitution.
    sqlx::query(
        "DELETE FROM dictionary.entry_contents WHERE normalized_term=ANY(ARRAY['tomato','orange'])",
    )
    .execute(&pool)
    .await
    .unwrap();
    for _ in 0..2 {
        structured_request(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            spec.clone(),
        )
        .await;
    }
    let jobs = sqlx::query_scalar::<_, Value>(query)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    sqlx::query("UPDATE learning_source.multiselect_review_jobs SET attempts=3,available_at=clock_timestamp()+interval '1 hour' WHERE context->>'word'='bank'").execute(&pool).await.unwrap();
    let cooling = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        spec.clone(),
    )
    .await;
    assert!(
        cooling["choice"]["unavailable_items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["reason"] != "preparing_distractors")
    );
    sqlx::query("UPDATE learning_source.multiselect_review_jobs SET available_at=clock_timestamp() WHERE context->>'word'='bank'").execute(&pool).await.unwrap();
    structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        spec.clone(),
    )
    .await;
    assert_eq!(jobs[0]["positives"].as_array().unwrap().len(), 1);
    assert!(!jobs[0].to_string().contains(list["id"].as_str().unwrap()));
    assert!(!jobs[0].to_string().contains("private"));
    assert!(
        tsz_rust::learning_tasks::question::structured::run_multiselect_review_once(&pool, &agent)
            .await
            .unwrap()
    );
    server.abort();
    let outcome:Value=sqlx::query_scalar("SELECT result FROM learning_source.multiselect_review_jobs WHERE NOT pending AND context->>'word'='bank'").fetch_one(&pool).await.unwrap();
    assert_eq!(outcome["approved"].as_array().unwrap().len(), 2);
    // Recommending two entries already in the list cannot conjure a third option.
    let after = structured_request(&f, "POST", "/api/v1/me/learning-plans/preview", spec).await;
    assert_eq!(after["eligible_count"], 0);
}

#[sqlx::test]
async fn migration_preserves_existing_rows_and_refuses_to_lose_a_selection(pool: PgPool) {
    let (f, _, _, body) = example(&pool).await;
    let down = include_str!("../../migrations/20261214070000_wordlist_meaning_selection.down.sql");
    let up = include_str!("../../migrations/20261214070000_wordlist_meaning_selection.up.sql");
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    sqlx::raw_sql(up).execute(&mut *tx).await.unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT meaning_selection IS NULL FROM wordlist_items WHERE wordlist_id=$1"
        )
        .bind(f.list)
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(call(&f, "POST", "/api/v1/me/wordlists", body).await.0, 200);
    let mut tx = pool.begin().await.unwrap();
    let error = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Cannot drop active wordlist meaning selections")
    );
    tx.rollback().await.unwrap();
}

#[sqlx::test]
async fn partially_available_preview_can_create_with_pending_recall(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.vocabulary_agent = Some(std::sync::Arc::new(
        tsz_rust::question_bank::worker::AgentConfig {
            base_url: "http://127.0.0.1:1".into(),
            outbound_token: "isolated-agent-token-with-32-characters".into(),
            client: reqwest::Client::new(),
        },
    ));
    f.state.multiselect_review_enabled = true;
    let fruit = published_entry_in(&f.state, "fruit", &["水果"], None, |_| {}).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'fruit','fruit','noun',$1,'test' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([{"glosses":["an edible product of a plant"],"translations":[{"code":"zh","word":"水果"}]}]))
        .execute(&pool).await.unwrap();
    let mut items = vec![selected_item(&pool, fruit).await];
    items.extend(
        f.entries
            .iter()
            .map(|entry| json!({"entry_id":entry,"private_note":""})),
    );
    let (code, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        json!({"idempotency_key":Uuid::now_v7(),"name":"水果","items":items}),
    )
    .await;
    assert_eq!(code, 200, "{list}");
    let mut spec = json!({"task_type":"longterm","wordlist_ids":[list["id"]],"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"});
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        spec.clone(),
    )
    .await;
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"], "preparing_distractors",
        "{preview}"
    );
    assert!(preview["can_create"] == true, "{preview}");
    spec["idempotency_key"] = json!(Uuid::now_v7());
    spec["accept_partial_choice"] = json!(true);
    spec["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    spec["name"] = json!("保留能练的题");
    structured_request(&f, "POST", "/api/v1/me/learning-plans", spec).await;
}

pub(super) async fn selected_item(pool: &PgPool, entry: Uuid) -> Value {
    let (publication,snap):(Uuid,Value)=sqlx::query_as("SELECT publication_id,snapshot FROM learning_source.current_publications WHERE entry_id=$1").bind(entry).fetch_one(pool).await.unwrap();
    let def = snap["meanings"]["pos"][0]["senses"][0]["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["definition_mode"] == "zh_definition")
        .unwrap();
    json!({"entry_id":entry,"private_note":"","meaning_selection":{"publication_id":publication,"definition_ids":[def["id"]]}})
}
#[sqlx::test]
async fn matching_wordlists_are_independent_of_click_order(pool: PgPool) {
    let (f, _, ids, mut body) = example(&pool).await;
    let one = structured_request(&f, "POST", "/api/v1/me/wordlists", body.clone()).await;
    for (defs, count) in [(vec![ids[1], ids[0]], 2), (vec![ids[2], ids[0]], 0)] {
        body["idempotency_key"] = json!(Uuid::now_v7());
        body["items"][0]["meaning_selection"]["definition_ids"] = json!(defs);
        let two = structured_request(&f, "POST", "/api/v1/me/wordlists", body.clone()).await;
        let spec = json!({"task_type":"longterm","wordlist_ids":[one["id"],two["id"]],"question_type":"multi_select_en_to_zh","choice_policy":"strict_tiered_v1"});
        let preview =
            structured_request(&f, "POST", "/api/v1/me/learning-plans/preview", spec).await;
        assert_eq!(preview["eligible_count"], count, "{preview}");
    }
}
