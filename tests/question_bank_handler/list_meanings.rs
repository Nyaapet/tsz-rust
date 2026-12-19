use super::*;
use wordlists_support::next::published_entry_in;

pub(super) async fn example(pool: &PgPool) -> (Fixture, Uuid, Vec<Uuid>, Value) {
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
async fn class_single_choice_grades_the_frozen_option_id(pool: PgPool) {
    use wordlists_support::classroom::{assignment, request};
    let f = fixture(&pool).await;
    let (_, work) = assignment(&f.state, &f.auth, &json!(f.list), &["single_choice"]).await;
    let (status, turn) = request(
        &f.state,
        &f.auth,
        "GET",
        &format!("{work}/next"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    let question = &turn["question"];
    assert_eq!(question["question_type"], "single_choice");
    assert_eq!(question["meaning_choice"]["spelling"], "apple");
    let options = question["meaning_choice"]["options"].as_array().unwrap();
    assert_eq!(options.len(), 4);
    let correct = options
        .iter()
        .find(|option| option["definition"] == "苹果")
        .unwrap();
    let path = format!("{work}/answers");
    let mut input =
        json!({"question_id":question["id"],"answer":"苹果","idempotency_key":Uuid::now_v7()});
    let (status, _) = request(&f.state, &f.auth, "POST", &path, input.clone()).await;
    assert!(status.is_client_error());
    input["answer"] = correct["option_id"].clone();
    let (status, result) = request(&f.state, &f.auth, "POST", &path, input).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["correct"], true);
    assert_eq!(result["answer"], "苹果");
}

#[sqlx::test]
async fn class_multiselect_uses_selected_meanings_without_leaking_keys(pool: PgPool) {
    use wordlists_support::classroom::{assignment_from_lists, request};
    let (f, _, _, mut body) = example(&pool).await;
    let (status, list) = call(&f, "POST", "/api/v1/me/wordlists", body.clone()).await;
    assert_eq!(status, 200, "{list}");
    body["name"] = json!("相同词义的另一份词表");
    body["idempotency_key"] = json!(Uuid::now_v7());
    let (status, alternate) = call(&f, "POST", "/api/v1/me/wordlists", body).await;
    assert_eq!(status, 200, "{alternate}");
    let (task, work) = assignment_from_lists(
        &f.state,
        &f.auth,
        &[list["id"].clone(), alternate["id"].clone()],
        &["multi_select"],
    )
    .await;
    let (status, turn) = request(
        &f.state,
        &f.auth,
        "GET",
        &format!("{work}/next"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    assert_eq!(turn["question"]["question_type"], "multi_select");
    let options = turn["question"]["multi_select"]["options"]
        .as_array()
        .unwrap();
    assert_eq!(options.len(), 4);
    assert!(options.iter().all(|o| o.as_object().unwrap().len() == 2));
    let selected: Vec<_> = options
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("银行" | "河岸")))
        .map(|o| &o["option_id"])
        .collect();
    let input = json!({"question_id":turn["question"]["id"],"answer":"","selected_option_ids":selected,"idempotency_key":Uuid::now_v7()});
    let path = format!("{work}/answers");
    let (status, answer) = request(&f.state, &f.auth, "POST", &path, input.clone()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["correct"], true);
    let (_, detail) = request(
        &f.state,
        &f.auth,
        "GET",
        &format!("/api/v1/teacher/tasks/{task}"),
        Value::Null,
    )
    .await;
    assert_eq!(detail["members"][0]["progress"]["correct"], 1, "{detail}");
    sqlx::query(
        "UPDATE wordlists SET classroom_generation=classroom_generation+1 WHERE id=$1::uuid",
    )
    .bind(list["id"].as_str().unwrap())
    .execute(&pool)
    .await
    .unwrap();
    let (status, replay) = request(&f.state, &f.auth, "POST", &path, input).await;
    assert_eq!(
        status, 409,
        "第二份词表未撤销，不应允许回放第一份词表的题目：{replay}"
    );
}

#[sqlx::test]
async fn class_multiselect_with_stale_distractor_does_not_block_spelling(pool: PgPool) {
    use wordlists_support::classroom::{assignment, request};
    let (f, _, _, body) = example(&pool).await;
    let (status, list) = call(&f, "POST", "/api/v1/me/wordlists", body).await;
    assert_eq!(status, 200, "{list}");
    let (task, work) = assignment(
        &f.state,
        &f.auth,
        &list["id"],
        &["multi_select", "spelling"],
    )
    .await;
    // Mark one frozen option as referring to a superseded publication.
    let changed = sqlx::query("UPDATE class_goals SET exercise=jsonb_set(exercise,'{answer,multi_select,options,0,source,publication_id}',to_jsonb(gen_random_uuid())) WHERE task_id=$1::uuid AND exercise->'answer' ? 'multi_select'")
        .bind(task).execute(&pool).await.unwrap();
    assert!(changed.rows_affected() > 0);
    let (status, turn) = request(
        &f.state,
        &f.auth,
        "GET",
        &format!("{work}/next"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    assert_eq!(turn["question"]["question_type"], "spelling");
    assert_eq!(turn["work"]["blocked"], true);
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
            assert!(result["answer_id"].is_string());
            assert_eq!(
                structured_request(&f, "POST", &path, input).await["answer_id"],
                result["answer_id"]
            );
            if attempt >= 3 && sets.len() > 1 {
                break;
            }
        }
        assert!(sets.len() > 1, "only reshuffled the same choices: {sets:?}");
    }
}

#[sqlx::test]
async fn same_draw_is_independent_of_previously_answered_choices(pool: PgPool) {
    let (f, _, ids, mut body) = example(&pool).await;
    body["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[0]]);
    body["items"].as_array_mut().unwrap().truncate(1);
    let list = structured_request(&f, "POST", "/api/v1/me/wordlists", body).await;
    // Fix only the private seed in this isolated database. Each public question
    // ID is different and every draw after the first has prior answers.
    sqlx::raw_sql(
        "CREATE FUNCTION fixed_draw() RETURNS trigger LANGUAGE plpgsql AS $$
          BEGIN NEW.seed := '16256ba3-c049-4106-bdf3-487957ab4193'; RETURN NEW; END $$;
         CREATE TRIGGER fixed_draw BEFORE INSERT ON learning_runs
         FOR EACH ROW EXECUTE FUNCTION fixed_draw()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut history = None;
    let mut sets = std::collections::HashSet::new();
    let mut questions = std::collections::HashSet::new();
    for _ in 0..4 {
        let (run, page) = practice(&f, &list["id"], "choice_en_to_zh").await;
        let q = &page["items"][0];
        assert!(questions.insert(q["id"].clone()));
        assert!(run.get("seed").is_none() && q.get("run_seed").is_none());
        let options = q["meaning_choice"]["options"].as_array().unwrap();
        let mut labels: Vec<_> = options
            .iter()
            .map(|o| o["definition"].as_str().unwrap().to_owned())
            .collect();
        labels.sort();
        sets.insert(labels);
        let right = options.iter().find(|o| o["definition"] == "银行").unwrap();
        let result = structured_request(
            &f,
            "POST",
            &learning_tasks_support::answer_path(&run),
            learning_tasks_support::answer_body(q, right["option_id"].as_str().unwrap()),
        )
        .await;
        assert_eq!(result["is_correct"], true);
        if history.is_none() {
            let path = format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            );
            let graded = structured_request(&f, "GET", &path, Value::Null).await;
            history = Some((path, graded));
        }
    }
    assert_eq!(
        sets.len(),
        1,
        "public IDs or previous answers changed the draw: {sets:?}"
    );
    let (path, old) = history.unwrap();
    assert_eq!(old, structured_request(&f, "GET", &path, Value::Null).await);
}

#[sqlx::test]
async fn list_retry_freezes_one_new_question_and_keeps_the_graded_parent(pool: PgPool) {
    let f = fixture(&pool).await;
    let mut items = Vec::new();
    // The fruit fixture has duplicate dictionary readings under spelling
    // aliases. A selected positive needs one uniquely aligned reading.
    for (word, label, gloss) in [
        ("desk", "书桌", "a table for writing"),
        ("pencil", "铅笔", "an implement with graphite"),
        ("chair", "椅子", "a seat with a back"),
        ("book", "书籍", "a set of printed pages"),
    ] {
        let id = published_entry_in(&f.state, word, &[label], None, |_| {}).await;
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
            SELECT id,$1,$1,'noun',$2,'test' FROM dictionary.datasets WHERE status='active'")
            .bind(word)
            .bind(json!([{"glosses":[gloss],"translations":[{"code":"zh","word":label}]}]))
            .execute(&pool).await.unwrap();
        items.push(selected_item(&pool, id).await);
    }
    let list = structured_request(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        json!({"name":"重练","idempotency_key":Uuid::now_v7(),"items":items}),
    )
    .await;
    let plan = begin_configured_practice(
        &f,
        json!({
            "task_type":"longterm","wordlist_ids":[list["id"]],"question_type":"choice_en_to_zh",
            "choice_policy":"strict_tiered_v1","practice_mode":"mastery_v1",
            "daily_question_count":null,"schedule":null
        }),
        STRUCTURED_CAPS,
    )
    .await;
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
    let before = structured_request(&f, "GET", &path, Value::Null).await;
    assert_eq!(before["items"].as_array().unwrap().len(), 4);
    let parent = &before["items"][0];
    let body =
        json!({"idempotency_key":Uuid::now_v7(),"question_id":parent["id"],"answer":"不确定"});
    let answer = learning_tasks_support::answer_path(&run);
    let result = structured_request(&f, "POST", &answer, body.clone()).await;
    assert_eq!(result["is_correct"], false);
    assert!(result["answer_id"].is_string());
    let after = structured_request(&f, "GET", &path, Value::Null).await;
    assert_eq!(after["items"].as_array().unwrap().len(), 5);
    assert_eq!(
        after["items"][0]["meaning_choice"],
        parent["meaning_choice"]
    );
    assert_eq!(
        after["items"][0]["feedback"]["answer_id"],
        result["answer_id"]
    );
    let retry = &after["items"][4];
    assert_eq!(retry["practice_kind"], "retry");
    assert_ne!(retry["id"], parent["id"]);
    assert_eq!(
        retry["meaning_choice"]["spelling"],
        parent["meaning_choice"]["spelling"]
    );
    assert_eq!(
        retry["meaning_choice"]["options"].as_array().unwrap().len(),
        4
    );
    assert!(retry["feedback"].is_null());
    assert_eq!(
        structured_request(&f, "POST", &answer, body).await["answer_id"],
        result["answer_id"]
    );
    assert_eq!(
        after,
        structured_request(&f, "GET", &path, Value::Null).await
    );
}

#[sqlx::test]
async fn rank_only_checked_supplements_without_blocking_preview(pool: PgPool) {
    let (mut f, _, ids, mut body) = example(&pool).await;
    let app = axum::Router::new().route(
        "/v2/learning/multiselect/rank",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            assert_eq!(body["scope"], "wordlist");
            assert_eq!(body["word"], "bank");
            assert_eq!(body["level"], "A1");
            assert_eq!(body["direction"], "en_to_zh");
            assert_eq!(body["positives"][0]["definition"], "银行");
            assert!(
                body["other_meanings"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("储备"))
            );
            let options = body["candidates"].as_array().unwrap();
            let mut labels: Vec<_> = options
                .iter()
                .map(|c| c["definition"].as_str().unwrap())
                .collect();
            labels.sort();
            assert_eq!(labels, ["橙子", "番茄"]);
            assert!(!body.to_string().contains("entry_id"));
            axum::Json(json!({"ordered_ids":["C02","C01"],"suitable_count":1}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let agent = std::sync::Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: url,
        outbound_token: "isolated-agent-token-with-32-characters".into(),
        client: reqwest::Client::new(),
    });
    body["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[0]]);
    let (code, list) = call(&f, "POST", "/api/v1/me/wordlists", body).await;
    assert_eq!(code, 200, "{list}");
    let spec = json!({"task_type":"longterm","wordlist_ids":[list["id"]],"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"});
    let path = "/api/v1/me/learning-plans/preview";
    let plain = structured_request(&f, "POST", path, spec.clone()).await;
    assert!(plain["can_create"] == true, "{plain}");
    let query =
        "SELECT context FROM learning_source.multiselect_review_jobs WHERE context->>'word'='bank'";
    assert!(
        sqlx::query_scalar::<_, Value>(query)
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    f.state.vocabulary_agent = Some(agent.clone());
    f.state.multiselect_review_enabled = true;
    for _ in 0..2 {
        let ready = structured_request(&f, "POST", path, spec.clone()).await;
        assert_eq!(ready["preview_fingerprint"], plain["preview_fingerprint"]);
    }
    let jobs = sqlx::query_scalar::<_, Value>(query)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["positives"].as_array().unwrap().len(), 1);
    assert!(!jobs[0].to_string().contains(list["id"].as_str().unwrap()));
    assert!(!jobs[0].to_string().contains("private"));
    sqlx::query("UPDATE learning_source.multiselect_review_jobs SET attempts=3,available_at=clock_timestamp()+interval '1 hour'").execute(&pool).await.unwrap();
    let cooling = structured_request(&f, "POST", path, spec.clone()).await;
    assert_eq!(cooling["preview_fingerprint"], plain["preview_fingerprint"]);
    sqlx::query(
        "UPDATE learning_source.multiselect_review_jobs SET available_at=clock_timestamp()",
    )
    .execute(&pool)
    .await
    .unwrap();
    structured_request(&f, "POST", path, spec.clone()).await;
    assert!(
        tsz_rust::learning_tasks::question::structured::run_multiselect_review_once(&pool, &agent)
            .await
            .unwrap()
    );
    server.abort();
    let outcome:Value=sqlx::query_scalar("SELECT result FROM learning_source.multiselect_review_jobs WHERE NOT pending AND context->>'word'='bank'").fetch_one(&pool).await.unwrap();
    assert_eq!(outcome["ranking"]["ordered_ids"], json!(["C02", "C01"]));
    assert_eq!(outcome["ranking"]["suitable_count"], 1);
    assert_eq!(outcome["approved"], json!([]));
    let ranked = structured_request(&f, "POST", path, spec.clone()).await;
    assert_eq!(ranked["preview_fingerprint"], plain["preview_fingerprint"]);
    let (_, page) = practice(&f, &list["id"], "choice_en_to_zh").await;
    let labels: Vec<_> = page["items"][0]["meaning_choice"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["definition"].as_str().unwrap())
        .collect();
    for expected in ["苹果", "香蕉", "银行"] {
        assert!(labels.contains(&expected), "{labels:?}");
    }
    sqlx::query(
        "DELETE FROM dictionary.entry_contents WHERE normalized_term=ANY(ARRAY['tomato','orange'])",
    )
    .execute(&pool)
    .await
    .unwrap();
    let after = structured_request(&f, "POST", path, spec).await;
    assert_eq!(after["eligible_count"], 0);
    assert_eq!(
        sqlx::query_scalar::<_, Value>(query)
            .fetch_all(&pool)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test]
async fn verified_recall_can_reach_a_publication_past_the_first_page(pool: PgPool) {
    let (f, _, ids, mut body) = example(&pool).await;
    wordlists_support::next::set_archived(&pool, f.entries[2], true).await;
    wordlists_support::next::set_archived(&pool, f.entries[3], true).await;
    for i in 0..64 {
        published_entry_in(&f.state, &format!("sample{i}"), &["无证据"], None, |_| {}).await;
    }
    let melon = published_entry_in(&f.state, "melon", &["甜瓜"], None, |_| {}).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'melon','melon','noun',$1,'late-source' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([{"glosses":["a sweet fruit"],"translations":[{"code":"zh","word":"甜瓜"}]}])).execute(&pool).await.unwrap();
    body["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[0]]);
    let list = structured_request(&f, "POST", "/api/v1/me/wordlists", body).await;
    let (_, page) = practice(&f, &list["id"], "choice_en_to_zh").await;
    let q = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["meaning_choice"]["spelling"] == "bank")
        .unwrap();
    let mut labels: Vec<_> = q["meaning_choice"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["definition"].as_str().unwrap())
        .collect();
    labels.sort_unstable();
    assert_eq!(labels, ["甜瓜", "苹果", "银行", "香蕉"]);
    wordlists_support::next::set_archived(&pool, melon, true).await;
    let after=structured_request(&f,"POST","/api/v1/me/learning-plans/preview",json!({"task_type":"longterm","wordlist_ids":[list["id"]],"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"})).await;
    assert_eq!(after["eligible_count"], 0);
}

#[sqlx::test]
async fn later_choice_page_can_keep_more_compatible_wordlist_entries(pool: PgPool) {
    let (f, _, ids, mut body) = example(&pool).await;
    for &entry in &f.entries[2..] {
        wordlists_support::next::set_archived(&pool, entry, true).await;
    }
    for (word, label, gloss) in [
        ("pear", "梨", "a tapering orchard crop"),
        ("lime", "酸橙", "a tart tropical citrus"),
    ] {
        published_entry_in(&f.state, word, &[label], None, |_| {}).await;
        // These fixture readings each conflict with the local banana, but
        // are compatible with one another and with the local apple.
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
            SELECT id,$1,$1,'noun',$2,'owned-fixture' FROM dictionary.datasets WHERE status='active'")
            .bind(word)
            .bind(json!([{"glosses":[gloss],"hypernyms":[{"word":"banana"}],"translations":[{"code":"zh","word":label}]}]))
            .execute(&pool).await.unwrap();
    }
    for i in 0..62 {
        published_entry_in(&f.state, &format!("sample{i}"), &["无证据"], None, |_| {}).await;
    }
    published_entry_in(&f.state, "plum", &["李子"], None, |_| {}).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
        SELECT id,'plum','plum','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([{"glosses":["a small drupe"],"translations":[{"code":"zh","word":"李子"}]}]))
        .execute(&pool).await.unwrap();
    body["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[0]]);
    let list = structured_request(&f, "POST", "/api/v1/me/wordlists", body).await;
    let (_, page) = practice(&f, &list["id"], "choice_zh_to_en").await;
    let question = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["prompt"]["definition"] == "银行")
        .expect("the selected reading must be issued");
    let spellings: std::collections::HashSet<_> = question["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["spelling"].as_str().unwrap())
        .collect();
    assert_eq!(
        spellings,
        std::collections::HashSet::from(["bank", "apple", "banana", "plum"])
    );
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
async fn partial_plan_still_works_when_a_target_lacks_safe_candidates(pool: PgPool) {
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
        preview["choice"]["unavailable_items"][0]["reason"], "insufficient_distractors",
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

#[sqlx::test]
async fn identical_aliases_are_allowed_but_conflicting_readings_are_not(pool: PgPool) {
    let (f, _, ids, mut body) = example(&pool).await;
    body["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[0]]);
    let list = structured_request(&f, "POST", "/api/v1/me/wordlists", body).await;
    wordlists_support::next::set_archived(&pool, f.entries[3], true).await;
    let input = json!({"task_type":"longterm","wordlist_ids":[list["id"]],"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"});
    let path = "/api/v1/me/learning-plans/preview";
    let before = structured_request(&f, "POST", path, input.clone()).await;
    assert!(before["eligible_count"].as_i64().unwrap() > 0, "{before}");
    // Ordering of translations can differ across spelling aliases of one reading.
    for (key, words) in [
        ("orange", ["橙子", "甜橙"]),
        ("alternate2", ["甜橙", "橙子"]),
    ] {
        let changed=sqlx::query("UPDATE dictionary.entry_contents SET senses=jsonb_set(senses,'{0,translations}',$1) WHERE source_key=$2")
            .bind(json!(words.map(|word|json!({"code":"zh","word":word})))).bind(key).execute(&pool).await.unwrap();
        assert_eq!(changed.rows_affected(), 1);
    }
    let reordered = structured_request(&f, "POST", path, input.clone()).await;
    assert!(
        !reordered["choice"]["unavailable_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["spelling"] == "bank"),
        "{reordered}"
    );
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'orange-other','orange','noun',$1,'ambiguous-fixture' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([{"glosses":["a second independent interpretation"],"translations":[{"code":"zh","word":"橙子"}]}])).execute(&pool).await.unwrap();
    let after = structured_request(&f, "POST", path, input).await;
    assert!(
        after["choice"]["unavailable_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["spelling"] == "bank" && i["reason"] == "insufficient_distractors"),
        "{after}"
    );
}

#[sqlx::test]
async fn compatible_local_combination_can_require_more_than_twelve_entries(pool: PgPool) {
    let (f, _, ids, mut body) = example(&pool).await;
    body["items"][0]["meaning_selection"]["definition_ids"] = json!([ids[0]]);
    body["items"].as_array_mut().unwrap().truncate(1);
    for i in 0..14 {
        let word = format!("fixture{i}");
        let label = if i < 12 {
            "衣物"
        } else if i == 12 {
            "海边的灯塔"
        } else {
            "从山上落下的瀑布"
        };
        let entry = published_entry_in(&f.state, &word, &[label], None, |_| {}).await;
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,$1,$1,'noun',$2,'test' FROM dictionary.datasets WHERE status='active'")
            .bind(word).bind(json!([{"glosses":[format!("distinct{i}")],"translations":[{"code":"zh","word":label}]}])).execute(&pool).await.unwrap();
        body["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"entry_id":entry,"private_note":""}));
    }
    let list = structured_request(&f, "POST", "/api/v1/me/wordlists", body).await;
    let (_, page) = practice(&f, &list["id"], "choice_en_to_zh").await;
    let q = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["meaning_choice"]["spelling"] == "bank")
        .unwrap();
    let labels: std::collections::HashSet<_> = q["meaning_choice"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["definition"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        std::collections::HashSet::from(["银行", "衣物", "海边的灯塔", "从山上落下的瀑布"])
    );
}
