use super::*;

fn strict_multi_select(list: Value) -> Value {
    json!({
        "task_type": "longterm", "wordlist_ids": [list],
        "daily_question_count": null, "schedule": null,
        "question_type": "multi_select_en_to_zh", "choice_policy": "strict_tiered_v1"
    })
}

fn retain_primary_form(draft: &mut Value) {
    let editor = &mut draft["form_editor"];
    editor["contents"].as_array_mut().unwrap().truncate(1);
    editor["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    editor["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
}

#[sqlx::test]
async fn multi_select_can_use_a_safe_single_alternative_from_a_form_list(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let cricket: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='cricket'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let mut plural = wordlists_support::next::form_editor("crickets", "crickets");
    let mut form = plural["pos"][0]["forms"][0].take();
    form["form_type"] = json!("plural");
    let form_id = form["id"].clone();
    wordlists_support::next::republish(&pool, cricket, |draft| {
        draft["grammar_structures"][0]["variants"][0]["content"]["text"] =
            json!("a cricket / crickets");
        let editor = &mut draft["form_editor"];
        editor["contents"]
            .as_array_mut()
            .unwrap()
            .push(plural["contents"][0].take());
        editor["pos"][0]["forms"].as_array_mut().unwrap().push(form);
        editor["pos"][0]["form_groups"][0]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":Uuid::now_v7(),"form_id":form_id}));
    })
    .await;
    let mut input = strict_multi_select(list.clone());
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(preview["eligible_count"], 2, "{preview}");
    input["name"] = json!("词形列表多选");
    input["idempotency_key"] = json!(Uuid::now_v7());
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
    let questions = structured_request(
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
        questions["items"][0]["multi_select"]["text"], "a cricket",
        "{questions}"
    );
    let question = &questions["items"][0];
    let selected: Vec<_> = question["multi_select"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀")))
        .map(|o| o["option_id"].clone())
        .collect();
    assert_eq!(selected.len(), 2, "{question}");
    let receipt = structured_request(&f,"POST",&learning_tasks_support::answer_path(&run),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":question["id"],"selected_option_ids":selected})).await;
    assert_eq!(receipt["is_correct"], true, "{receipt}");
    let reread = structured_request(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(reread["items"][0]["answered"], true, "{reread}");

    // A slash is not by itself evidence that every alternative means the same word.
    wordlists_support::next::republish(&pool, cricket, |draft| {
        draft["grammar_structures"][0]["variants"][0]["content"]["text"] =
            json!("a cricket / a bat");
    })
    .await;
    let unsafe_preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list),
    )
    .await;
    assert_eq!(unsafe_preview["eligible_count"], 0, "{unsafe_preview}");
}

#[sqlx::test]
async fn single_choice_can_align_a_published_sense_using_its_own_translation(pool: PgPool) {
    let f = fixture(&pool).await;
    let pear = wordlists_support::next::published_entry_with_draft(
        &pool,
        "pear",
        &["梨"],
        None,
        |draft| {
            draft["senses"][0]["definitions"][0]["text"] = json!("梨树所结的果实");
        },
    )
    .await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,'pear','pear','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([{"glosses":["sweet fruit of a pear tree"],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":"梨"}]}]))
        .execute(&pool).await.unwrap();
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[pear]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let preview=structured_request(&f,"POST","/api/v1/me/learning-plans/preview",json!({
        "task_type":"longterm","wordlist_ids":[list["id"]],"daily_question_count":null,"schedule":null,
        "question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"
    })).await;
    assert_eq!(preview["eligible_count"], 1, "{preview}");
}

#[sqlx::test]
async fn single_choice_does_not_borrow_another_senses_translation(pool: PgPool) {
    let f = fixture(&pool).await;
    let pear = wordlists_support::next::published_entry_with_draft(
        &pool,
        "pear",
        &["果实", "梨"],
        None,
        |draft| {
            draft["senses"][0]["definitions"][0]["text"] = json!("树木结出的可食果实");
            draft["senses"][1]["definitions"][0]["text"] = json!("另一个义项的说明");
        },
    )
    .await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,'pear','pear','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([{"glosses":["sweet fruit of a pear tree"],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":"梨"}]}]))
        .execute(&pool).await.unwrap();
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[pear]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let preview=structured_request(&f,"POST","/api/v1/me/learning-plans/preview",json!({"task_type":"longterm","wordlist_ids":[list["id"]],"daily_question_count":null,"schedule":null,"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"})).await;
    assert!(
        preview["choice"]["unavailable_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["definition"] == "树木结出的可食果实"
                && item["reason"] == "target_unaligned"),
        "{preview}"
    );
}

#[sqlx::test]
async fn single_choice_rejects_ambiguous_dictionary_sense_matches(pool: PgPool) {
    let f = fixture(&pool).await;
    let pear = wordlists_support::next::published_entry_with_draft(
        &pool,
        "pear",
        &["梨"],
        None,
        |draft| {
            draft["senses"][0]["definitions"][0]["text"] = json!("梨树结出的果实");
        },
    )
    .await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,'pear','pear','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'")
        .bind(json!([
            {"glosses":["sweet fruit"],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":"梨"}]},
            {"glosses":["a pear tree"],"hypernyms":[{"word":"tree"}],"translations":[{"code":"zh","word":"梨"}]}
        ])).execute(&pool).await.unwrap();
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[pear]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let preview=structured_request(&f,"POST","/api/v1/me/learning-plans/preview",json!({"task_type":"longterm","wordlist_ids":[list["id"]],"daily_question_count":null,"schedule":null,"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1"})).await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"],
        "target_unaligned"
    );
}

#[sqlx::test]
async fn single_choice_does_not_treat_single_character_equivalent_as_wrong(pool: PgPool) {
    let f = fixture(&pool).await;
    // Leave only two unrelated distractors, so using nashi is the only way
    // an unsafe implementation could produce a four-option question.
    wordlists_support::next::set_archived(&pool, f.entries[2], true).await;
    wordlists_support::next::set_archived(&pool, f.entries[3], true).await;
    let pear = wordlists_support::next::published_entry_with_draft(
        &pool,
        "pear",
        &["梨"],
        None,
        |draft| {
            draft["senses"][0]["definitions"][0]["text"] = json!("梨树所结的果实");
        },
    )
    .await;
    wordlists_support::next::published_entry_with_draft(
        &pool,
        "nashi",
        &["梨子"],
        None,
        |draft| {
            draft["senses"][0]["definitions"][0]["text"] = json!("梨的果实");
        },
    )
    .await;
    for (word, chinese, gloss) in [
        ("pear", "梨", "sweet fruit of a pear tree"),
        ("nashi", "梨子", "crisp fruit of an asian tree"),
    ] {
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,$1,$1,'noun',$2,'owned-fixture' FROM dictionary.datasets WHERE status='active'")
            .bind(word).bind(json!([{"glosses":[gloss],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":chinese}]}]))
            .execute(&pool).await.unwrap();
    }
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[pear]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        json!({
            "task_type":"longterm", "wordlist_ids":[list["id"]], "daily_question_count":null,
            "schedule":null, "question_type":"choice_en_to_zh", "choice_policy":"strict_tiered_v1"
        }),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    let item = super::list_meanings::selected_item(&pool, pear).await;
    let list = structured_request(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        json!({"idempotency_key":Uuid::now_v7(),"name":"梨","items":[item]}),
    )
    .await;
    for kind in ["choice_en_to_zh", "choice_zh_to_en"] {
        let preview=structured_request(&f,"POST","/api/v1/me/learning-plans/preview",json!({"task_type":"longterm","wordlist_ids":[list["id"]],"question_type":kind,"choice_policy":"strict_tiered_v1"})).await;
        assert_eq!(preview["eligible_count"], 0, "{kind}: {preview}");
    }
}

#[sqlx::test]
async fn single_choice_aligns_distractors_using_their_own_translations(pool: PgPool) {
    let f = fixture(&pool).await;
    wordlists_support::next::republish(&pool, f.entries[1], |draft| {
        retain_primary_form(draft);
        draft["senses"][0]["definitions"][0]["text"] = json!("弯曲的黄色热带水果");
    })
    .await;
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        json!({
            "task_type":"longterm", "wordlist_ids":[f.list], "daily_question_count":null,
            "schedule":null, "question_type":"choice_en_to_zh", "choice_policy":"strict_tiered_v1"
        }),
    )
    .await;
    assert_eq!(preview["eligible_count"], 1, "{preview}");
}

#[sqlx::test]
async fn single_choice_rejects_distractors_that_share_approved_translations(pool: PgPool) {
    let f = fixture(&pool).await;
    wordlists_support::next::republish(&pool, f.entries[1], |draft| {
        retain_primary_form(draft);
        draft["senses"][0]["definitions"][0]["text"] = json!("弯曲的黄色热带水果");
        draft["senses"][0]["equivalents"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id":Uuid::now_v7(), "locale":"zh-Hans", "text":"苹果"
            }));
    })
    .await;
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        json!({
            "task_type":"longterm", "wordlist_ids":[f.list], "daily_question_count":null,
            "schedule":null, "question_type":"choice_en_to_zh", "choice_policy":"strict_tiered_v1"
        }),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");

    // A collision between two wrong options also makes the choice ambiguous.
    wordlists_support::next::republish(&pool, f.entries[1], |draft| {
        draft["senses"][0]["equivalents"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["text"] != "苹果");
        draft["senses"][0]["equivalents"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id":Uuid::now_v7(), "locale":"zh-Hans", "text":"梨"
            }));
    })
    .await;
    wordlists_support::next::republish(&pool, f.entries[2], |draft| {
        retain_primary_form(draft);
        draft["senses"][0]["equivalents"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id":Uuid::now_v7(), "locale":"zh-Hans", "text":"梨子"
            }));
    })
    .await;
    let collision = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        json!({
            "task_type":"longterm", "wordlist_ids":[f.list], "daily_question_count":null,
            "schedule":null, "question_type":"choice_en_to_zh", "choice_policy":"strict_tiered_v1"
        }),
    )
    .await;
    assert_eq!(collision["eligible_count"], 0, "{collision}");
}

#[sqlx::test]
async fn structured_context_sense_uses_the_highlighted_form_as_a_correct_option(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let entry = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM lexicon_next.entries WHERE headword='cricket'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut alternate = wordlists_support::next::form_editor("crickets", "crackets");
    let mut form = alternate["pos"][0]["forms"][0].take();
    form["form_type"] = json!("plural");
    let form_id = form["id"].clone();
    wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][1]["depends_on_context"] = json!(true);
        draft["grammar_structures"][0]["variants"][0]["content"]["text"] = json!("of crickets");
        let editor = &mut draft["form_editor"];
        editor["contents"]
            .as_array_mut()
            .unwrap()
            .push(alternate["contents"][0].take());
        editor["pos"][0]["forms"].as_array_mut().unwrap().push(form);
        editor["pos"][0]["form_groups"][0]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": Uuid::now_v7(), "form_id": form_id}));
    })
    .await;

    let mut input = strict_multi_select(list.clone());
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(preview["eligible_count"], 2, "{preview}");
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    input["name"] = json!("语境多选");
    input["idempotency_key"] = json!(Uuid::now_v7());
    let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", input).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let run = structured_request(&f, "POST", &path, learning_tasks_support::start_body(None)).await;
    let questions = structured_request(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    let question = &questions["items"][0];
    assert_eq!(
        question["multi_select"]["text"], "of crickets",
        "{question}"
    );
    let id: Uuid = serde_json::from_value(question["id"].clone()).unwrap();
    let options: Value = sqlx::query_scalar(
        "SELECT answer_snapshot#>'{multi_select,options}' FROM learning_questions WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut correct = options
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["correct"] == true)
        .map(|o| (o["definition"].as_str().unwrap(), &o["source"]["form_id"]))
        .collect::<Vec<_>>();
    correct.sort_unstable_by_key(|(definition, _)| *definition);
    assert_eq!(correct, vec![("板球", &form_id), ("蟋蟀", &form_id)]);

    let spelling = structured_request(&f, "POST", "/api/v1/me/learning-plans/preview", json!({
        "task_type": "longterm", "wordlist_ids": [list],
        "daily_question_count": null, "schedule": null, "question_type": "form_spelling_zh_to_en"
    })).await;
    assert_eq!(spelling["eligible_count"], 1, "{spelling}");
}

#[sqlx::test]
async fn structured_context_recalls_distractors_on_first_publication(pool: PgPool) {
    let f = fixture(&pool).await;
    structured_cricket_list(&pool, &f).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT dataset_id,'crickete','crickete',pos,senses,source_locator FROM dictionary.entry_contents WHERE source_key='cricket'")
        .execute(&pool).await.unwrap();
    let entry = wordlists_support::next::published_entry_with_draft(
        &pool, "crickete", &["板球", "蟋蟀"], None, |draft| {
            let structure = Uuid::now_v7();
            draft["grammar_structures"] = json!([{
                "id": structure, "part_of_speech": "noun", "sub_pos": draft["senses"][0]["sub_pos"],
                "variants": [{"id": Uuid::now_v7(), "locale": "en", "content": {"version": 2, "text": "crickete", "annotations": []}}]
            }]);
            for sense in draft["senses"].as_array_mut().unwrap() {
                sense["depends_on_context"] = json!(true);
                let definition = &mut sense["definitions"][0];
                definition.as_object_mut().unwrap().remove("grammar_unbound");
                definition["grammar_structure_id"] = json!(structure);
            }
        }
    ).await;
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entry]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list["id"].clone()),
    )
    .await;
    assert_eq!(preview["eligible_count"], 2, "{preview}");
    let cached: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dictionary.choice_semantics WHERE normalized_term='crickete')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!cached, "preview must keep unindexed evidence read-only");
}

#[sqlx::test]
async fn structured_context_does_not_count_two_translations_of_one_dictionary_sense(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let entry = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM lexicon_next.entries WHERE headword='cricket'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    wordlists_support::next::republish(&pool, entry, |draft| {
        draft["senses"][0]["definitions"][0]["text"] = json!("促织");
        draft["senses"][0]["equivalents"][0]["text"] = json!("促织");
    })
    .await;
    sqlx::query("UPDATE dictionary.entry_contents SET senses=$1 WHERE source_key='cricket'")
        .bind(json!([{"glosses":["jumping chirping six-legged animal"],
            "hypernyms":[{"word":"insect"},{"word":"sport"}],
            "translations":[{"code":"zh","word":"蟋蟀"},{"code":"zh","word":"促织"}]}]))
        .execute(&pool)
        .await
        .unwrap();

    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"], "overlapping_correct_options",
        "{preview}"
    );
}

#[sqlx::test]
async fn shared_approved_translation_is_an_alignment_gap_without_overlap_evidence(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let entry: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='cricket'")
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::republish(&pool, entry, |draft| {
        for sense in draft["senses"].as_array_mut().unwrap() {
            sense["equivalents"].as_array_mut().unwrap().push(json!({
                "id":Uuid::now_v7(),"locale":"zh-Hans","text":"共同叫法"
            }));
        }
    })
    .await;
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0);
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"],
        "evidence_incomplete"
    );
}

#[sqlx::test]
async fn structured_multiselect_does_not_fill_a_topic_shortage_with_safe_unrelated_options(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    // The material distinction remains. The plant reading has no matching topic;
    // the other reading of the same headword cannot lend its sports topic.
    sqlx::query(
        "UPDATE dictionary.entry_contents
         SET senses = jsonb_set(senses #- '{0,topics}', '{1,topics}', '[\"ball-games\"]')
         WHERE source_key='squash'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let input = strict_multi_select(list);
    let preview = structured_request(&f, "POST", "/api/v1/me/learning-plans/preview", input).await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"],
        "insufficient_distractors",
    );
}

async fn hide_mock_review_candidates_from_topic_recall(pool: &PgPool) {
    // Keep the fixture's thematic evidence on the exact readings while
    // exercising worker discovery of entries missing from the recall index.
    sqlx::query("UPDATE dictionary.choice_semantics
         SET domains=ARRAY(SELECT unnest(domains) EXCEPT SELECT unnest(ARRAY['ball-games','field-ecology']))
         WHERE normalized_term IN ('polo','squash')")
        .execute(pool)
        .await
        .unwrap();
}

async fn review_cricket_list(pool: &PgPool) -> (Fixture, Value) {
    let f = fixture(pool).await;
    let list = structured_cricket_list(pool, &f).await;
    sqlx::query(
        "UPDATE dictionary.entry_contents SET senses=senses - 1
         WHERE source_key IN ('polo','squash')",
    )
    .execute(pool)
    .await
    .unwrap();

    hide_mock_review_candidates_from_topic_recall(pool).await;

    (f, list)
}

#[sqlx::test]
async fn retired_wordlist_expansion_never_calls_agent_or_stalls_structured_reviews(pool: PgPool) {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tsz_rust::{
        learning_tasks::question::structured::run_multiselect_review_once,
        question_bank::worker::AgentConfig,
    };
    let (mut f, list) = review_cricket_list(&pool).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let app = axum::Router::new().fallback(move || async move {
        seen.fetch_add(1, Ordering::SeqCst);
        StatusCode::SERVICE_UNAVAILABLE
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent = Arc::new(AgentConfig {
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        outbound_token: "isolated-agent-token-with-32-characters".into(),
        client: reqwest::Client::new(),
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    f.state.vocabulary_agent = Some(agent.clone());
    f.state.multiselect_review_enabled = true;
    structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list),
    )
    .await;
    // A pre-upgrade wordlist job shares the old version with live grammar jobs.
    let rows=sqlx::query("INSERT INTO learning_source.multiselect_review_jobs(cache_key,publication_id,context,available_at)
        SELECT $1,publication_id,jsonb_set(context,'{wordlist}','true'),available_at-interval '1 minute'
        FROM learning_source.multiselect_review_jobs WHERE context->>'version'='context-review-v8'")
        .bind(vec![9u8;32]).execute(&pool).await.unwrap();
    assert_eq!(rows.rows_affected(), 1);
    assert!(run_multiselect_review_once(&pool, &agent).await.unwrap());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let retired: bool = sqlx::query_scalar(
        "SELECT NOT pending AND leased_until IS NULL AND result->'approved'='[]'::jsonb
        FROM learning_source.multiselect_review_jobs WHERE cache_key=$1",
    )
    .bind(vec![9u8; 32])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(retired);
    assert!(run_multiselect_review_once(&pool, &agent).await.unwrap());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[sqlx::test]
async fn background_multiselect_review_is_scoped_and_fail_closed(pool: PgPool) {
    use std::sync::{Arc, Mutex};
    use tsz_rust::{
        learning_tasks::question::structured::run_multiselect_review_once,
        question_bank::worker::AgentConfig,
    };

    let (mut f, list) = review_cricket_list(&pool).await;
    sqlx::query(
        "UPDATE student_profiles SET cefr_level='C2',english_variant='AmE' WHERE user_id=$1",
    )
    .bind(f.auth.subject)
    .execute(&pool)
    .await
    .unwrap();
    wordlists_support::next::published_entry(&pool, "field cricket", &["草间鸣虫"]).await;
    sqlx::query(
        "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'field cricket','field cricket','noun',$1,'structured-practice-test'
         FROM dictionary.datasets WHERE status='active'",
    )
    .bind(json!([{
        "glosses":["nocturnal hopper found among grasses"],
        "topics":["field-ecology"],
        "hypernyms":[{"word":"insect"}],
        "translations":[{"code":"zh","word":"草间鸣虫"}]
    }]))
    .execute(&pool)
    .await
    .unwrap();

    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let invalid = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let pause_second_round = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let app = axum::Router::new()
        .route("/v2/learning/multiselect/expand", axum::routing::post({
            let calls = calls.clone();
            move |axum::Json(body): axum::Json<Value>| {
                calls.lock().unwrap().push(body.clone());
                let result = body["positives"].as_array().unwrap().iter().map(|item| {
                    json!({"positive_id":item["id"],"terms":[{"en":"polo","zh":"马球衫"},{"en":"squash","zh":"西葫芦植株"},{"en":"field cricket","zh":"草间鸣虫"}]})
                }).collect::<Vec<_>>();
                async move { axum::Json(json!({"queries":result})) }
            }
        }))
        .route("/v2/learning/multiselect/review", axum::routing::post({
            let calls = calls.clone();
            let invalid = invalid.clone();
            let pause_second_round = pause_second_round.clone();
            move |axum::Json(body): axum::Json<Value>| {
                calls.lock().unwrap().push(body.clone());
                let invalid = invalid.load(std::sync::atomic::Ordering::Relaxed);
                let checks = body["positives"].as_array().unwrap().iter().rev()
                    .map(|item|json!({"positive_id":item["id"],"verdict":"distinct"})).collect::<Vec<_>>();
                assert_eq!(checks.len(),2);
                let candidates = body["candidates"].as_array().unwrap();
                assert!(candidates.iter().any(|row| row["definition"] == "草间鸣虫"));
                assert!((2..=3).contains(&candidates.len()));
                let pause = pause_second_round.load(std::sync::atomic::Ordering::Relaxed)
                    && candidates.last().unwrap()["id"] == "C01";
                let mut results = candidates.iter().rev()
                    .map(|item|json!({"id":item["id"],"verdict":"eligible","checks":checks})).collect::<Vec<_>>();
                if invalid { results[0]["id"]=json!("C99"); }
                if pause { results.clear(); }
                async move { axum::Json(json!({"pause":pause,"reviews":results})) }
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let real_agent = std::env::var("TSZ_TEST_MULTISELECT_AGENT_URL").ok();
    if let Some(url) = &real_agent {
        let parsed = reqwest::Url::parse(url).unwrap();
        assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    }
    let mock_requests = real_agent.is_none();
    let agent = Arc::new(AgentConfig {
        base_url: real_agent.unwrap_or(base_url),
        outbound_token: "isolated-agent-token-with-32-characters".into(),
        client: reqwest::Client::new(),
    });
    f.state.vocabulary_agent = Some(agent.clone());
    f.state.multiselect_review_enabled = true;

    let endpoint = "/api/v1/me/learning-plans/preview";
    let mut input = strict_multi_select(list);
    input["practice_mode"] = json!("mastery_v1");
    const PREPARING: &str = "多选题正在准备，请稍后重新预览";
    for _ in 0..2 {
        let preview = structured_request(&f, "POST", endpoint, input.clone()).await;
        assert_eq!(preview["eligible_count"], 0, "{preview}");
        assert_eq!(preview["reasons"][0], PREPARING);
    }
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_source.multiselect_review_jobs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(jobs, 1);
    assert!(calls.lock().unwrap().is_empty());

    assert!(run_multiselect_review_once(&pool, &agent).await.unwrap());
    assert!(!run_multiselect_review_once(&pool, &agent).await.unwrap());
    let backing_off = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(backing_off["eligible_count"], 0);
    assert_eq!(backing_off["reasons"][0], PREPARING, "{backing_off}");
    invalid.store(false, std::sync::atomic::Ordering::Relaxed);
    sqlx::query(
        "UPDATE learning_source.multiselect_review_jobs
         SET available_at=clock_timestamp(), lease_token=$1, leased_until=clock_timestamp()-interval '1 second'",
    )
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await
    .unwrap();
    let (a, b) = tokio::join!(
        run_multiselect_review_once(&pool, &agent),
        run_multiselect_review_once(&pool, &agent)
    );
    assert_ne!(a.unwrap(), b.unwrap());
    let preview = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(preview["eligible_count"], 2, "{preview}");
    assert_eq!(
        structured_request(&f, "POST", endpoint, input.clone()).await["preview_fingerprint"],
        preview["preview_fingerprint"]
    );
    if mock_requests {
        let taken = calls.lock().unwrap();
        assert_eq!(taken.len(), 5);
        assert_eq!(taken[3]["candidates"].as_array().unwrap().len(), 3);
        let order = |i: usize| {
            taken[i]["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>()
        };
        let mut reversed = order(3);
        reversed.reverse();
        assert_eq!(reversed, order(4));
    }

    let mut creation = input.clone();
    creation["idempotency_key"] = json!(Uuid::now_v7());
    creation["name"] = json!("后台准备多选题");
    creation["accept_partial_choice"] = json!(true);
    creation["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", creation).await;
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
    let question = &structured_request(&f, "GET", &path, Value::Null).await["items"][0];
    let options = question["multi_select"]["options"].as_array().unwrap();
    let labels: std::collections::BTreeSet<_> = options
        .iter()
        .map(|o| o["definition"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        std::collections::BTreeSet::from(["板球", "蟋蟀", "马球衫", "西葫芦植株"])
    );
    assert_eq!(question["multi_select"]["text"], "cricket");
    let selected = options
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀")))
        .map(|o| o["option_id"].clone())
        .collect::<Vec<_>>();
    let receipt=structured_request(&f,"POST",&learning_tasks_support::answer_path(&run),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":question["id"],"selected_option_ids":selected})).await;
    assert_eq!(receipt["is_correct"], true, "{receipt}");
    let r = structured_request(&f, "GET", &path, Value::Null).await;
    assert_eq!(r["items"][0]["answered"], true);

    let polo: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::republish(&pool, polo, |draft| {
        draft["senses"][0]["definitions"][0]["text"] = json!("有翻领的短袖上衣");
    })
    .await;
    hide_mock_review_candidates_from_topic_recall(&pool).await;
    let cycle_endpoint = format!(
        "/api/v1/me/learning-plans/{}/cycles/preview",
        plan["task"]["id"].as_str().unwrap()
    );
    let cycle_input = json!({
        "operation": "refresh_sources",
        "after_cycle_id": plan["current_cycle"]["id"],
        "expected_revision": plan["task"]["revision"]
    });
    let stale_cycle = structured_request(&f, "POST", &cycle_endpoint, cycle_input.clone()).await;
    assert_eq!(stale_cycle["preview"]["eligible_count"], 0);
    assert_eq!(
        stale_cycle["preview"]["reasons"][0], PREPARING,
        "{stale_cycle}"
    );

    let stale = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(stale["eligible_count"], 0, "{stale}");
    assert_eq!(stale["reasons"][0], PREPARING, "{stale}");
    let board = "/api/v1/me/study-tasks";
    let before_review = structured_request(&f, "GET", board, Value::Null).await;
    assert_eq!(
        before_review["items"][0]["blocked"], true,
        "{before_review}"
    );
    assert!(run_multiselect_review_once(&pool, &agent).await.unwrap());
    let refreshed = structured_request(&f, "POST", &cycle_endpoint, cycle_input).await;
    assert_eq!(refreshed["preview"]["eligible_count"], 2, "{refreshed}");

    let after_review = structured_request(&f, "GET", board, Value::Null).await;
    assert_eq!(after_review["items"][0]["blocked"], false, "{after_review}");

    if mock_requests {
        let publication = "SELECT current_publication_id,wordlist_archive_generation
                           FROM learning_source.next_entries WHERE id=$1";
        let before: (Uuid, i64) = sqlx::query_as(publication)
            .bind(polo)
            .fetch_one(&pool)
            .await
            .unwrap();
        wordlists_support::next::set_archived(&pool, polo, true).await;
        wordlists_support::next::set_archived(&pool, polo, false).await;
        hide_mock_review_candidates_from_topic_recall(&pool).await;
        let restored: (Uuid, i64) = sqlx::query_as(publication)
            .bind(polo)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(before.0, restored.0);
        assert_ne!(restored.1, before.1);
        let restored = structured_request(&f, "POST", endpoint, input.clone()).await;
        assert_eq!(restored["eligible_count"], 0, "{restored}");
        assert_eq!(restored["reasons"][0], PREPARING, "{restored}");

        pause_second_round.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(run_multiselect_review_once(&pool, &agent).await.unwrap());
        let paused = structured_request(&f, "POST", endpoint, input).await;
        assert_eq!(paused["eligible_count"], 0, "{paused}");
        assert_ne!(paused["reasons"][0], PREPARING, "{paused}");
        assert!(!run_multiselect_review_once(&pool, &agent).await.unwrap());
    }
    server.abort();
}

#[sqlx::test]
async fn multiselect_queue_recovers_without_retrying_withdrawn_sources(pool: PgPool) {
    use std::sync::Arc;
    use tokio::sync::Notify;
    use tsz_rust::{
        learning_tasks::question::structured::run_multiselect_review_once,
        question_bank::worker::AgentConfig,
    };

    let (mut f, list) = review_cricket_list(&pool).await;
    let entered = Arc::new(Notify::new());
    let app = axum::Router::new().route(
        "/v2/learning/multiselect/expand",
        axum::routing::post({
            let entered = entered.clone();
            move || async move {
                entered.notify_one();
                std::future::pending::<StatusCode>().await
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent = Arc::new(AgentConfig {
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        outbound_token: "isolated-test-token".into(),
        client: reqwest::Client::new(),
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    f.state.vocabulary_agent = Some(agent.clone());
    f.state.multiselect_review_enabled = true;
    let endpoint = "/api/v1/me/learning-plans/preview";
    let input = strict_multi_select(list);
    let preview = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(preview["eligible_count"], 0);
    sqlx::query("UPDATE learning_source.multiselect_review_jobs SET attempts=2")
        .execute(&pool)
        .await
        .unwrap();

    let worker = tokio::spawn({
        let pool = pool.clone();
        let agent = agent.clone();
        async move { run_multiselect_review_once(&pool, &agent).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    sqlx::query(
        "UPDATE learning_source.multiselect_review_jobs SET leased_until=clock_timestamp()-interval '1 second'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let expired = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(expired["eligible_count"], 0);
    assert_eq!(
        expired["reasons"][0], "所选内容暂不可出所选题型，请查看不可用原因",
        "{expired}"
    );
    assert!(!run_multiselect_review_once(&pool, &agent).await.unwrap());

    sqlx::query(
        "UPDATE learning_source.multiselect_review_jobs SET available_at=clock_timestamp()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let recovered = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(
        recovered["choice"]["unavailable_items"][0]["reason"],
        "preparing_distractors"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i16>(
            "SELECT attempts FROM learning_source.multiselect_review_jobs"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    sqlx::query(
        "UPDATE learning_source.multiselect_review_jobs
         SET attempts=3, available_at=clock_timestamp()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let exhausted = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(
        exhausted["choice"]["unavailable_items"][0]["reason"],
        "insufficient_distractors"
    );
    assert!(!run_multiselect_review_once(&pool, &agent).await.unwrap());

    sqlx::query(
        "UPDATE dictionary.datasets SET version='new-fixture-version' WHERE status='active'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let ready = structured_request(&f, "POST", endpoint, input).await;
    assert_eq!(
        ready["choice"]["unavailable_items"][0]["reason"],
        "preparing_distractors"
    );

    let cricket: Uuid =
        sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='cricket'")
            .fetch_one(&pool)
            .await
            .unwrap();
    wordlists_support::next::set_archived(&pool, cricket, true).await;
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_multiselect_review_once(&pool, &agent),
        )
        .await
        .expect("withdrawn work should not reach the blocked agent")
        .unwrap()
    );
    assert!(!run_multiselect_review_once(&pool, &agent).await.unwrap());
    server.abort();
}

#[sqlx::test]
async fn unclassified_verb_frame_does_not_spend_model_calls(pool: PgPool) {
    use std::sync::Arc;
    use tsz_rust::question_bank::worker::AgentConfig;
    let mut f = fixture(&pool).await;
    let sub:String=sqlx::query_scalar("SELECT s.code FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id WHERE p.code='verb' ORDER BY s.code LIMIT 1").fetch_one(&pool).await.unwrap();
    let verb = |word: &str, glosses: &[&str]| {
        let pool = pool.clone();
        let sub = sub.clone();
        let word = word.to_owned();
        let glosses: Vec<String> = glosses.iter().map(|x| x.to_string()).collect();
        async move {
            wordlists_support::next::published_entry_with_draft(&pool,&word,&glosses.iter().map(String::as_str).collect::<Vec<_>>(),None,|draft|{
                draft["form_editor"]["pos"][0]["pos"]=json!("verb");
                for s in draft["senses"].as_array_mut().unwrap() {s["part_of_speech"]=json!("verb");s["sub_pos"]=json!(sub);}
                if word=="draw" {
                    let structure=Uuid::now_v7();
                    draft["grammar_structures"]=json!([{"id":structure,"part_of_speech":"verb","sub_pos":sub,"variants":[{"id":Uuid::now_v7(),"locale":"en","content":{"version":2,"text":"draw + object","annotations":[]}}]}]);
                    for sense in draft["senses"].as_array_mut().unwrap() {
                        sense["definitions"][0].as_object_mut().unwrap().remove("grammar_unbound");
                        sense["definitions"][0]["grammar_structure_id"]=json!(structure);
                    }
                }
            }).await
        }
    };
    let draw = verb("draw", &["画出某物", "拉动某物"]).await;
    let drag = verb("drag", &["拖动某物"]).await;
    let fold = verb("fold", &["把某物折叠"]).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
        SELECT id,'draw-evidence','draw','verb',$1,'isolated-fixture'
        FROM dictionary.datasets WHERE status='active'")
        .bind(json!([
            {"glosses":["create a picture"],"translations":[{"code":"zh","word":"画出某物"}]},
            {"glosses":["pull or move something"],"translations":[{"code":"zh","word":"拉动某物"}]}
        ])).execute(&pool).await.unwrap();
    for (word, definition, gloss) in [
        ("drag", "拖动某物", "haul a burden along the ground"),
        ("fold", "把某物折叠", "bend one part over another"),
    ] {
        sqlx::query(
            "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
             SELECT id,$1,$1,'verb',$2,'isolated-fixture'
             FROM dictionary.datasets WHERE status='active'",
        )
        .bind(word)
        .bind(json!([{"glosses":[gloss],"translations":[{"code":"zh","word":definition}]}]))
        .execute(&pool)
        .await
        .unwrap();
    }
    f.state.vocabulary_agent = Some(Arc::new(AgentConfig {
        base_url: "http://127.0.0.1:1".into(),
        outbound_token: "fixture-outbound-token".into(),
        client: reqwest::Client::new(),
    }));
    f.state.multiselect_review_enabled = true;
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[draw, drag, fold]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let input = strict_multi_select(list["id"].clone());
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"],
        "evidence_incomplete"
    );
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_source.multiselect_review_jobs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(queued, 0);
}

#[sqlx::test]
async fn nested_seed_meanings_cannot_be_two_correct_options(pool: PgPool) {
    let f = fixture(&pool).await;
    let seed = wordlists_support::next::published_entry_with_draft(
        &pool,
        "seed",
        &["植物种子", "果实里的籽"],
        None,
        |draft| {
            let id = Uuid::now_v7();
            draft["grammar_structures"] = json!([{
                "id": id, "part_of_speech": "noun", "sub_pos": draft["senses"][0]["sub_pos"],
                "variants": [{"id": Uuid::now_v7(), "locale": "en", "content": {
                    "version": 2, "text": "a seed", "annotations": []
                }}]
            }]);
            for sense in draft["senses"].as_array_mut().unwrap() {
                sense["definitions"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("grammar_unbound");
                sense["definitions"][0]["grammar_structure_id"] = json!(id);
            }
        },
    )
    .await;
    sqlx::query(
        "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'seed','seed','noun',$1,'structured-practice-test'
         FROM dictionary.datasets WHERE status='active'",
    )
    .bind(json!([
        {"glosses":["propagule from which a plant develops"],
         "translations":[{"code":"zh","word":"植物种子"}]},
        {"glosses":["pip found inside fruit"],"hypernyms":[{"word":"seed"}],
         "translations":[{"code":"zh","word":"果实里的籽"}]}
    ]))
    .execute(&pool).await.unwrap();
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[seed]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list["id"].clone()),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    let mut item = super::list_meanings::selected_item(&pool, seed).await;
    let id:Uuid=sqlx::query_scalar("SELECT (snapshot#>>'{meanings,pos,0,senses,1,definitions,0,id}')::uuid FROM learning_source.current_publications WHERE entry_id=$1").bind(seed).fetch_one(&pool).await.unwrap();
    item["meaning_selection"]["definition_ids"]
        .as_array_mut()
        .unwrap()
        .push(json!(id));
    let list = structured_request(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        json!({"idempotency_key":Uuid::now_v7(),"name":"seed","items":[item]}),
    )
    .await;
    let from_list = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list["id"].clone()),
    )
    .await;
    assert_eq!(from_list["eligible_count"], 0, "{from_list}");
    assert_eq!(
        from_list["choice"]["unavailable_items"][0]["reason"],
        "overlapping_correct_options"
    );
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"], "overlapping_correct_options",
        "{preview}"
    );
}

#[sqlx::test]
async fn a_dictionary_reading_outside_the_published_options_still_blocks_a_distractor(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let input = strict_multi_select(list);
    let path = "/api/v1/me/learning-plans/preview";
    let before = structured_request(&f, "POST", path, input.clone()).await;
    assert_eq!(before["eligible_count"], 2, "{before}");
    sqlx::query(
        "UPDATE dictionary.entry_contents SET senses=senses || $1 WHERE source_key='cricket'",
    )
    .bind(json!([{"glosses":["short wooden stool"],
            "hypernyms":[{"word":"manufactured object"}],
            "translations":[{"code":"zh","word":"小矮凳"}]}]))
    .execute(&pool)
    .await
    .unwrap();
    let preview = structured_request(&f, "POST", path, input.clone()).await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"],
        "insufficient_distractors"
    );

    sqlx::query(
        "UPDATE dictionary.entry_contents SET senses=(senses - 2) || $1 WHERE source_key='cricket'",
    )
    .bind(
        json!([{"glosses":["alternative form of another term"],"tags":["alt-of"],
        "alt_of":[{"word":"unmapped reading"}]}]),
    )
    .execute(&pool)
    .await
    .unwrap();
    let unresolved = structured_request(&f, "POST", path, input).await;
    assert_eq!(unresolved["eligible_count"], 0, "{unresolved}");
    assert_eq!(
        unresolved["choice"]["unavailable_items"][0]["reason"],
        "evidence_incomplete"
    );
}

async fn published_replay_word(
    state: &AppState,
    word: &str,
    pos: &str,
    meaning_labels: &[&str],
    frame: Option<&str>,
) -> Uuid {
    let sub: String = sqlx::query_scalar(
        "SELECT s.code FROM catalog.sub_parts_of_speech s
         JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id
         WHERE p.code=$1 ORDER BY s.code LIMIT 1",
    )
    .bind(pos)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    wordlists_support::next::published_entry_in(state, word, meaning_labels, None, |draft| {
        draft["form_editor"]["pos"][0]["pos"] = json!(pos);
        let structure = Uuid::now_v7();
        if let Some(text) = frame {
            draft["grammar_structures"] = json!([{
                "id": structure, "part_of_speech": pos, "sub_pos": sub,
                "variants": [{"id": Uuid::now_v7(), "locale": "en", "content": {
                    "version": 2, "text": text, "annotations": []
                }}]
            }]);
        }
        for sense in draft["senses"].as_array_mut().unwrap() {
            sense["part_of_speech"] = json!(pos);
            sense["sub_pos"] = json!(sub);
            if frame.is_some() {
                sense["definitions"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("grammar_unbound");
                sense["definitions"][0]["grammar_structure_id"] = json!(structure);
            }
        }
    })
    .await
}

#[sqlx::test]
async fn publication_queues_preparation_before_student_preview(pool: PgPool) {
    use std::sync::Arc;
    use tsz_rust::learning_tasks::question::structured::prepare_published_multiselect_once;
    use tsz_rust::question_bank::worker::AgentConfig;

    let mut f = fixture(&pool).await;
    f.state.vocabulary_agent = Some(Arc::new(AgentConfig {
        base_url: "http://127.0.0.1:1".into(),
        outbound_token: "local-replay-placeholder".into(),
        client: reqwest::Client::new(),
    }));
    f.state.multiselect_review_enabled = true;
    sqlx::query("UPDATE student_profiles SET cefr_level='C2',english_variant='AmE'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'cricket','cricket','noun',$1,'structured-practice-test'
         FROM dictionary.datasets WHERE status='active'",
    )
    .bind(json!([
        {"glosses":["outdoor bat and ball game"],"hypernyms":[{"word":"competitive sport"}],"translations":[{"code":"zh","word":"板球"}]},
        {"glosses":["jumping insect making chirping noises"],"hypernyms":[{"word":"insect"}],"translations":[{"code":"zh","word":"蟋蟀"}]}
    ]))
    .execute(&pool).await.unwrap();
    let word = published_replay_word(
        &f.state,
        "cricket",
        "noun",
        &["板球", "蟋蟀"],
        Some("a cricket"),
    )
    .await;
    assert!(prepare_published_multiselect_once(&pool).await.unwrap());
    assert!(!prepare_published_multiselect_once(&pool).await.unwrap());
    let queued: Vec<(String, String)> = sqlx::query_as(
        "SELECT context->>'profile',context->>'level'
         FROM learning_source.multiselect_review_jobs ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        queued,
        [("AmE".into(), "C2".into()), ("BrE".into(), "C2".into())]
    );

    let (_, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[word]),
    )
    .await;
    let input = strict_multi_select(list["id"].clone());
    let path = "/api/v1/me/learning-plans/preview";
    let preview = structured_request(&f, "POST", path, input.clone()).await;
    assert_eq!(
        preview["choice"]["unavailable_items"][0]["reason"],
        "preparing_distractors"
    );
    let repeat = structured_request(&f, "POST", path, input.clone()).await;
    assert_eq!(
        preview["preview_fingerprint"],
        repeat["preview_fingerprint"]
    );
    let legacy = call_with_capabilities(
        &f,
        "POST",
        path,
        input,
        STRUCTURED_CAPS.trim_end_matches(",multiselect-diagnostics-v1"),
    )
    .await;
    assert_eq!(legacy.0, StatusCode::OK);
    assert_eq!(
        legacy.1["choice"]["unavailable_items"][0]["reason"],
        "insufficient_distractors"
    );
    let queued_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_source.multiselect_review_jobs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(queued_after, 2);
}

async fn add_formal_replay_source(pool: &PgPool) {
    let projection = std::env::var("TSZ_MULTISELECT_EVIDENCE_TSV").unwrap();
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(std::env::var("TSZ_MULTISELECT_EVIDENCE_MANIFEST").unwrap()).unwrap(),
    )
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut copy = tx
        .copy_in_raw(
            "COPY dictionary.multiselect_evidence_senses(spelling,pos,synset,evidence)
         FROM STDIN WITH (FORMAT csv, DELIMITER E'\\t')",
        )
        .await
        .unwrap();
    copy.read_from(tokio::fs::File::open(projection).await.unwrap())
        .await
        .unwrap();
    assert!(copy.finish().await.unwrap() > 100_000);
    sqlx::query(
        "INSERT INTO dictionary.multiselect_evidence_release(revision,manifest) VALUES($1,$2)",
    )
    .bind(manifest["rows_sha256"].as_str().unwrap())
    .bind(manifest)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn grade_and_reread_replay(
    f: &Fixture,
    mut input: Value,
    preview: &Value,
) -> Vec<(String, Vec<String>, Vec<String>)> {
    input["name"] = json!("隔离多选回放");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["accept_partial_choice"] = json!(true);
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(f, "POST", "/api/v1/me/learning-plans", input).await;
    let run = structured_request(
        f,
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
    let questions = structured_request(f, "GET", &path, Value::Null).await;
    let mut result = Vec::new();
    for question in questions["items"].as_array().unwrap() {
        let id: Uuid = serde_json::from_value(question["id"].clone()).unwrap();
        let snapshot: Value = sqlx::query_scalar(
            "SELECT answer_snapshot->'multi_select' FROM learning_questions WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
        let mut right = Vec::new();
        let mut wrong = Vec::new();
        let mut selected = Vec::new();
        for option in snapshot["options"].as_array().unwrap() {
            let label = option["definition"].as_str().unwrap().to_owned();
            if option["correct"] == true {
                right.push(label);
                selected.push(option["option_id"].clone());
            } else {
                wrong.push(label);
            }
        }
        right.sort();
        wrong.sort();
        let receipt = structured_request(f, "POST", &learning_tasks_support::answer_path(&run),
            json!({"idempotency_key":Uuid::now_v7(),"question_id":id,"selected_option_ids":selected})).await;
        assert_eq!(receipt["is_correct"], true, "{receipt}");
        result.push((
            snapshot["prompt"].as_str().unwrap().to_owned(),
            right,
            wrong,
        ));
    }
    let reread = structured_request(f, "GET", &path, Value::Null).await;
    assert_eq!(reread["items"].as_array().unwrap().len(), result.len());
    assert!(
        reread["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["answered"] == true)
    );
    result.sort();
    result
}

#[sqlx::test]
#[ignore = "requires the pinned public lexicons built by ops/build-multiselect-evidence.py"]
async fn public_lexicon_multiselect_replay(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("UPDATE student_profiles SET cefr_level='C2',english_variant='AmE'")
        .execute(&pool)
        .await
        .unwrap();
    add_formal_replay_source(&pool).await;
    let mut entries = Vec::new();
    for (word, pos, labels, prompt) in [
        (
            "bomb",
            "verb",
            &["轰炸", "考试不及格"][..],
            Some("bomb + object"),
        ),
        ("amputate", "verb", &["切除"][..], None),
        ("debilitate", "verb", &["使无力"][..], None),
        ("dolphin", "noun", &["海豚", "鲯鳅"][..], Some("a dolphin")),
        ("darter", "noun", &["蛇鹈鸟"][..], None),
        ("snipe", "noun", &["猎鸟"][..], None),
    ] {
        entries.push(published_replay_word(&f.state, word, pos, labels, prompt).await);
        // Use the reference definitions and translations verbatim. The fixture's
        // authored content selects the exact meanings displayed to the learner.
        sqlx::query(
            "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
             SELECT d.id,$1,$1,$2,jsonb_agg(jsonb_build_object(
                'glosses',jsonb_build_array(s.evidence->>'gloss'),
                'translations', (SELECT coalesce(jsonb_agg(jsonb_build_object('code','zh','word',l.label)),'[]')
                    FROM jsonb_array_elements_text(s.evidence->'labels') AS l(label))
             ) ORDER BY s.synset),'https://omwn.org/omw1.html'
             FROM dictionary.datasets d CROSS JOIN dictionary.multiselect_evidence_senses s
             WHERE d.status='active' AND s.spelling=$1 AND s.pos=$2 GROUP BY d.id",
        ).bind(word).bind(pos).execute(&pool).await.unwrap();
    }
    let (_, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&entries),
    )
    .await;
    let input = strict_multi_select(list["id"].clone());
    let endpoint = "/api/v1/me/learning-plans/preview";

    let release: (String, Value) = sqlx::query_as(
        "DELETE FROM dictionary.multiselect_evidence_release RETURNING revision,manifest",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let baseline = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(baseline["eligible_count"], 0, "{baseline}");
    sqlx::query(
        "INSERT INTO dictionary.multiselect_evidence_release(revision,manifest) VALUES($1,$2)",
    )
    .bind(&release.0)
    .bind(&release.1)
    .execute(&pool)
    .await
    .unwrap();

    let preview = structured_request(&f, "POST", endpoint, input.clone()).await;
    println!(
        "public replay baseline={} candidate={} unavailable={}",
        baseline["eligible_count"],
        preview["eligible_count"],
        preview["choice"]["unavailable_items"]
    );
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    let failures = preview["choice"]["unavailable_items"].as_array().unwrap();
    for spelling in ["dolphin", "bomb"] {
        assert_eq!(
            failures
                .iter()
                .filter(|item| {
                    item["spelling"] == spelling && item["reason"] == "insufficient_distractors"
                })
                .count(),
            2,
            "{preview}",
        );
    }
    let repeated = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(
        preview["preview_fingerprint"],
        repeated["preview_fingerprint"]
    );

    if let Some(path) = std::env::var_os("TSZ_MULTISELECT_EXPORT_FIXTURE") {
        let options = pool.connect_options();
        let output = std::process::Command::new("psql")
            .env("PGHOST", options.get_host())
            .env("PGPORT", options.get_port().to_string())
            .env("PGUSER", options.get_username())
            .env("PGDATABASE", options.get_database().unwrap())
            .args(["-XqAtw", "-v", "ON_ERROR_STOP=1", "-v"])
            .arg(format!("list_id={}", list["id"].as_str().unwrap()))
            .args([
                "-v",
                "candidates={}",
                "-f",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/ops/export-multiselect-replay.sql"
                ),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(&output.stdout)
            .unwrap();
    }

    let pull_relation: bool = sqlx::query_scalar(
        "SELECT evidence->'near' ? '01448100-v' FROM dictionary.multiselect_evidence_senses
         WHERE spelling='drag' AND pos='verb' AND synset='01453433-v'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        pull_relation,
        "WordNet drag points to the overlapping pull reading of draw"
    );
    let draw = published_replay_word(
        &f.state,
        "draw",
        "verb",
        &["画出某物", "拉动某物"],
        Some("draw + object"),
    )
    .await;
    let drag = published_replay_word(&f.state, "drag", "verb", &["拖动某物"], None).await;
    sqlx::query(
        "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'draw','draw','verb',$1,'public-replay-fixture'
         FROM dictionary.datasets WHERE status='active'",
    )
    .bind(json!([
        {"glosses":["make a drawing"],"translations":[{"code":"zh","word":"画出某物"}]},
        {"glosses":["cause to move by pulling"],"translations":[{"code":"zh","word":"拉动某物"}]}
    ])).execute(&pool).await.unwrap();
    let (_, near) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[draw, drag, entries[1], entries[2]]),
    )
    .await;
    let rejected = structured_request(
        &f,
        "POST",
        endpoint,
        strict_multi_select(near["id"].clone()),
    )
    .await;
    assert_eq!(rejected["eligible_count"], 0);
    assert!(
        rejected["choice"]["unavailable_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["spelling"] == "draw" && i["reason"] == "evidence_incomplete")
    );

    sqlx::query("DELETE FROM dictionary.multiselect_evidence_release")
        .execute(&pool)
        .await
        .unwrap();
    let retired = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(retired["eligible_count"], 0, "{retired}");
    sqlx::query(
        "INSERT INTO dictionary.multiselect_evidence_release(revision,manifest) VALUES($1,$2)",
    )
    .bind(&release.0)
    .bind(&release.1)
    .execute(&pool)
    .await
    .unwrap();
}

#[derive(serde::Deserialize)]
struct ReviewedTopicBatch {
    version: u8,
    topic: String,
    entries: Vec<ReviewedTopicEntry>,
}

#[derive(serde::Deserialize)]
struct ReviewedTopicEntry {
    word: String,
    pos: String,
    sub_pos: String,
    level: String,
    english_definition: String,
    chinese_definition: String,
    chinese_label: String,
    ipa: std::collections::HashMap<String, String>,
    #[serde(default)]
    forms: std::collections::BTreeMap<String, ReviewedTopicForm>,
    wordnet: String,
    dictionary: Vec<Value>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct ReviewedTopicForm {
    spelling: String,
    ipa: std::collections::HashMap<String, String>,
    #[serde(default)]
    irregular: bool,
}

/// Publish only through the native lexicon handlers in this disposable replay database.
async fn publish_reviewed_topic_batch(state: &AppState, path: &str) -> Vec<Value> {
    let pool = &state.pool;
    let batch: ReviewedTopicBatch = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(batch.version, 1);
    assert!(!batch.topic.is_empty() && (1..=32).contains(&batch.entries.len()));
    let mut seen = std::collections::HashSet::new();
    let mut report = Vec::new();
    for entry in batch.entries {
        assert!(matches!(entry.pos.as_str(), "noun" | "verb"));
        assert_eq!(entry.forms.len(), if entry.pos == "verb" { 4 } else { 0 });
        assert!(seen.insert(entry.word.clone()));
        let duplicate: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM lexicon_next.entries WHERE lower(headword)=lower($1))",
        )
        .bind(&entry.word)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!duplicate, "existing local word: {}", entry.word);

        let source_attested: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM dictionary.multiselect_evidence_senses
             WHERE spelling=$1 AND pos=$2 AND synset=$3 AND evidence->'labels' ? $4)",
        )
        .bind(&entry.word)
        .bind(&entry.pos)
        .bind(&entry.wordnet)
        .bind(&entry.chinese_label)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(
            source_attested,
            "missing exact release evidence: {}",
            entry.word
        );
        assert!(!entry.dictionary.is_empty());
        let inserted = sqlx::query(
            "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
             SELECT d.id,r.source_key,r.normalized_term,r.pos,r.senses,r.source_locator
             FROM dictionary.datasets d CROSS JOIN LATERAL
                 jsonb_populate_recordset(NULL::dictionary.entry_contents,$1) r
             WHERE d.status='active' AND r.normalized_term=$2",
        )
        .bind(json!(entry.dictionary))
        .bind(&entry.word)
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(inserted.rows_affected() as usize, entry.dictionary.len());

        let id =
            wordlists_support::next::published_entry_in(
                state,
                &entry.word,
                &[&entry.chinese_definition],
                None,
                |draft| {
                    let sense = &mut draft["senses"][0];
                    sense["part_of_speech"] = json!(entry.pos);
                    sense["sub_pos"] = json!(entry.sub_pos);
                    sense["level"] = json!(entry.level);
                    sense["definitions"][0]["level"] = json!(entry.level);
                    sense["definitions"][1]["level"] = json!(entry.level);
                    sense["definitions"][1]["text"] = json!(entry.english_definition);
                    sense["equivalents"][0]["text"] = json!(entry.chinese_label);
                    let editor = &mut draft["form_editor"];
                    editor["pos"][0]["pos"] = json!(entry.pos);
                    for dialect in ["uk", "us"] {
                        let ipa = &entry.ipa[dialect];
                        assert!(!ipa.is_empty());
                        let pronunciation = &mut editor["contents"][0]["regional_variants"]
                            [dialect]["pronunciations"][0];
                        pronunciation["dict_phonetic"] = json!(ipa);
                        pronunciation["actual_pron"] = json!(ipa);
                    }
                    for (kind, reading) in &entry.forms {
                        let spelling = &reading.spelling;
                        let mut inflected =
                            wordlists_support::next::form_editor(spelling, spelling);
                        let mut form = inflected["pos"][0]["forms"][0].take();
                        let mut content = inflected["contents"][0].take();
                        form["form_type"] = json!(kind);
                        for dialect in ["uk", "us"] {
                            let ipa = &reading.ipa[dialect];
                            assert!(!ipa.is_empty());
                            let pron =
                                &mut content["regional_variants"][dialect]["pronunciations"][0];
                            pron["dict_phonetic"] = json!(ipa);
                            pron["actual_pron"] = json!(ipa);
                            form["regional_bindings"][dialect]["is_regular"] =
                                json!(!reading.irregular);
                        }
                        editor["pos"][0]["form_groups"][0]["members"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!({"id":Uuid::now_v7(),"form_id":form["id"]}));
                        editor["pos"][0]["forms"].as_array_mut().unwrap().push(form);
                        editor["contents"].as_array_mut().unwrap().push(content);
                    }
                },
            )
            .await;

        let (publication, definition, published_pos, published_forms, has_choice_index): (
            Uuid, String, String, Value, bool
        ) = sqlx::query_as(
            "SELECT p.id,
                (SELECT d->>'text' FROM jsonb_array_elements(p.snapshot#>'{draft,senses,0,definitions}') d
                 WHERE d->>'locale'='zh-Hans'),
                p.snapshot#>>'{draft,senses,0,part_of_speech}',
                COALESCE((
                    SELECT jsonb_object_agg(form->>'form_type', jsonb_build_object(
                        'spelling',content#>>'{regional_variants,us,spelling}',
                        'ipa',jsonb_build_object(
                            'uk',content#>>'{regional_variants,uk,pronunciations,0,dict_phonetic}',
                            'us',content#>>'{regional_variants,us,pronunciations,0,dict_phonetic}'),
                        'irregular',NOT (form#>>'{regional_bindings,us,is_regular}')::boolean))
                    FROM jsonb_array_elements(p.snapshot#>'{draft,form_editor,pos,0,forms}') form
                    JOIN LATERAL jsonb_array_elements(p.snapshot#>'{draft,form_editor,contents}') content
                      ON content->>'id'=form->>'content_id'
                    WHERE form->>'form_type'<>'base'
                ), '{}'::jsonb),
                EXISTS(SELECT 1 FROM learning_source.next_choice_candidates c
                    WHERE c.publication_id=p.id AND c.entry_id=n.id
                      AND c.answer_profile='AmE' AND c.spelling=$2 AND c.part_of_speech=$3)
             FROM learning_source.next_entries n
             JOIN lexicon_next.publications p ON p.id=n.current_publication_id AND p.entry_id=n.id
             WHERE n.id=$1 AND n.teaching_eligible",
        )
        .bind(id)
        .bind(&entry.word)
        .bind(&entry.pos)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(definition, entry.chinese_definition);
        assert_eq!(published_pos, entry.pos);
        assert_eq!(published_forms, json!(entry.forms));
        assert!(
            has_choice_index,
            "not indexed for automatic recall: {}",
            entry.word
        );
        report.push(
            json!({"word":entry.word,"publication":publication,"indexed":has_choice_index,
                         "forms": published_forms}),
        );
    }
    report
}

#[sqlx::test]
#[ignore = "requires a locally available authorized replay bundle"]
async fn authorized_multiselect_replay(pool: PgPool) {
    use std::sync::Arc;
    use tsz_rust::learning_tasks::question::structured::run_multiselect_review_once;
    use tsz_rust::question_bank::worker::AgentConfig;

    assert!(matches!(
        pool.connect_options().get_host(),
        "127.0.0.1" | "localhost" | "::1"
    ));
    let path = std::env::var("TSZ_MULTISELECT_REPLAY_BUNDLE").unwrap();
    let bundle: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(bundle["version"], 1);
    assert_eq!(bundle["cefr_level"], "C2");
    assert_eq!(bundle["english_variant"], "AmE");
    let members: Vec<Uuid> = serde_json::from_value(bundle["members"].clone())
        .expect("replay requires native list members; custom entries require a separate fixture");
    let expected_members = std::env::var("TSZ_MULTISELECT_EXPECT_MEMBERS")
        .map(|v| v.parse().unwrap())
        .unwrap_or(30);
    assert_eq!(members.len(), expected_members);
    let extra: Vec<Uuid> = serde_json::from_value(bundle["candidate_ids"].clone()).unwrap();
    let expected: std::collections::HashSet<_> = members.iter().chain(&extra).copied().collect();
    let present: std::collections::HashSet<Uuid> = bundle["publications"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| serde_json::from_value(row["entry_id"].clone()).unwrap())
        .collect();
    assert_eq!(
        present.len(),
        expected.len(),
        "current reviewed publications must cover the selected UIDs"
    );
    assert!(
        present == expected,
        "bundle includes entries beyond the authorized scope"
    );

    let (mut state, auth) = account_deletion_support::setup_bound(&pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'C2','AmE')",
    )
    .bind(auth.subject)
    .execute(&pool)
    .await
    .unwrap();
    let actor = wordlists_support::admin(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    let count: i64 = sqlx::query_scalar(include_str!("../../ops/restore-multiselect-replay.sql"))
        .bind(&bundle)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(count as usize, expected.len());
    let dictionary = &bundle["dictionary_release"];
    if !dictionary.is_null() {
        let dataset: i64 = sqlx::query_scalar(
            "INSERT INTO dictionary.datasets(version,source_name,source_version,rules_version,terms_sha256,regions_sha256,status)
             VALUES($1,'Kaikki',$2,'multiselect-replay','','','active') RETURNING id",
        ).bind(dictionary["version"].as_str().unwrap()).bind(dictionary["source_version"].as_str().unwrap())
         .fetch_one(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
             SELECT $1,source_key,normalized_term,pos,senses,source_locator
             FROM jsonb_populate_recordset(NULL::dictionary.entry_contents,$2)",
        ).bind(dataset).bind(&bundle["dictionary"]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM dictionary.choice_semantics WHERE dataset_id=$1")
            .bind(dataset)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO dictionary.choice_semantics(dataset_id,source_key,normalized_term,pos,domains,equivalents,antonyms,meanings)
             SELECT $1,source_key,normalized_term,pos,domains,equivalents,antonyms,meanings
             FROM jsonb_populate_recordset(NULL::dictionary.choice_semantics,$2)",
        ).bind(dataset).bind(&bundle["semantics"]).execute(&mut *tx).await.unwrap();
        if let Some(sha) = dictionary["input_sha256"].as_str() {
            sqlx::query(
                "INSERT INTO dictionary.content_imports(dataset_id,input_sha256,source_locator,record_count,source_version,parser_version)
                 VALUES($1,$2,$3,$4,$5,$6)",
            ).bind(dataset).bind(sha).bind(dictionary["source_locator"].as_str().unwrap())
                .bind(bundle["dictionary"].as_array().unwrap().len() as i64)
                .bind(dictionary["contents_version"].as_str().unwrap())
                .bind(dictionary["parser_version"].as_str().unwrap())
                .execute(&mut *tx).await.unwrap();
        }
    }
    tx.commit().await.unwrap();
    if std::env::var_os("TSZ_MULTISELECT_EVIDENCE_TSV").is_some() {
        add_formal_replay_source(&pool).await;
    }

    let agent = std::env::var("TSZ_MULTISELECT_REPLAY_AGENT")
        .ok()
        .map(|base_url| {
            let url = reqwest::Url::parse(&base_url).expect("loopback Agent URL required");
            assert!(matches!(
                url.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]")
            ));
            assert!(url.username().is_empty() && url.password().is_none() && url.query().is_none());
            Arc::new(AgentConfig {
                base_url,
                outbound_token: std::env::var("TSZ_MULTISELECT_REPLAY_AGENT_TOKEN")
                    .expect("local service token required"),
                client: reqwest::Client::new(),
            })
        });
    state.multiselect_review_enabled = agent.is_some();
    state.vocabulary_agent = agent.clone();
    let f = Fixture {
        state,
        auth,
        list: Uuid::nil(),
        entries: vec![],
    };
    let new_entries = if let Ok(path) = std::env::var("TSZ_REPLAY_LEXICON_BATCH") {
        publish_reviewed_topic_batch(&f.state, &path).await
    } else {
        Vec::new()
    };
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&members),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "failed to create isolated list");
    if let Ok(path) = std::env::var("TSZ_CONTEXT_SINGLE_REPLAY_AUDIT") {
        report_contextual_single(&f, list["id"].clone(), &bundle, &path).await;
    }
    let input = strict_multi_select(list["id"].clone());
    let endpoint = "/api/v1/me/learning-plans/preview";
    let before = structured_request(&f, "POST", endpoint, input.clone()).await;
    let mut attempts = 0;
    if let Some(agent) = agent {
        // Never accelerate backoff or exceed the explicit run budget.
        let limit = std::env::var("TSZ_MULTISELECT_REPLAY_JOB_LIMIT")
            .map(|v| v.parse::<usize>().unwrap())
            .unwrap_or(12)
            .min(30);
        while attempts < limit && run_multiselect_review_once(&pool, &agent).await.unwrap() {
            attempts += 1;
        }
    }
    let after = structured_request(&f, "POST", endpoint, input.clone()).await;
    let repeat = structured_request(&f, "POST", endpoint, input.clone()).await;
    assert_eq!(after["preview_fingerprint"], repeat["preview_fingerprint"]);
    let questions = if after["eligible_count"] != 0 {
        grade_and_reread_replay(&f, input, &after).await
    } else {
        Vec::new()
    };
    let failures: Vec<_> = after["choice"]["unavailable_items"].as_array().unwrap().iter().map(|row|
        json!({"word":row["spelling"],"meaning":row["definition"],"reason":row["reason"]})).collect();
    println!(
        "{}",
        json!({
            "members":members.len(),"extra_candidates":extra.len(),"worker_jobs_run":attempts,
            "new_lexicon_entries":new_entries,
            "eligible_before_worker":before["eligible_count"],"eligible_after_worker":after["eligible_count"],
            "failures":failures,"graded_questions":questions,
        })
    );
}

async fn report_contextual_single(f: &Fixture, list: Value, bundle: &Value, path: &str) {
    use tsz_rust::learning_tasks::question::structured::replay_contextual_single;
    let audit: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let publication = bundle["publications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["publication_id"] == audit["replay_publication"])
        .expect("context audit must reference the current derived publication");
    let entry: Uuid = serde_json::from_value(publication["entry_id"].clone()).unwrap();
    let structures: Vec<_> = audit["contexts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                entry,
                serde_json::from_value(row["structure"].clone()).unwrap(),
            )
        })
        .collect();
    assert_eq!(structures.len(), 3);
    let mut tx = f.state.pool.begin().await.unwrap();
    let result = replay_contextual_single(
        &mut tx,
        &f.auth,
        &[serde_json::from_value(list).unwrap()],
        &structures,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(result.len(), structures.len());
    let mut contextual = Vec::new();
    let mut contextual_count = 0;
    for (row, original) in result
        .into_iter()
        .zip(audit["contexts"].as_array().unwrap())
    {
        assert_eq!(row.prompt, original["text"]);
        let received = if let Some(choice) = &row.choice {
            contextual_count += 1;
            let options = choice
                .content
                .options
                .iter()
                .map(|option| {
                    json!({
                        "definition": option.candidate.definition,
                        "correct": option.option_id == choice.content.correct_option_id,
                    })
                })
                .collect::<Vec<_>>();
            assert_eq!(
                row.grade_round_trip().unwrap(),
                Some(vec![false, false, false, true])
            );
            json!(options)
        } else {
            json!([])
        };
        contextual.push(json!({
            "prompt": row.prompt,
            "reason": row.reason,
            "target_synset": row.target_synset,
            "candidates": row.candidates,
            "options": received,
        }));
    }
    println!(
        "{}",
        json!({"contextual_single_count": contextual_count, "contextual_single": contextual})
    );
}

#[sqlx::test]
async fn contextual_single_replay_rejects_a_structure_with_two_bound_meanings(pool: PgPool) {
    use tsz_rust::learning_tasks::question::structured::replay_contextual_single;

    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let source: (Uuid, Uuid) = sqlx::query_as(
        "SELECT p.entry_id,(p.snapshot#>>'{draft,grammar_structures,0,id}')::uuid
         FROM lexicon_next.publications p JOIN lexicon_next.entries e ON e.id=p.entry_id
         JOIN learning_source.next_entries n ON n.current_publication_id=p.id
         WHERE e.headword='cricket'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let rows = replay_contextual_single(
        &mut tx,
        &f.auth,
        &[serde_json::from_value(list).unwrap()],
        &[(source.0, source.1)],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reason, Some("expected_one_correct_meaning"));
    assert!(rows[0].choice.is_none());
}

#[sqlx::test]
async fn contextual_single_recalls_formal_topics_from_outside_the_list(pool: PgPool) {
    use tsz_rust::learning_tasks::question::structured::replay_contextual_single;

    let f = fixture(&pool).await;
    let actor = wordlists_support::admin(&pool).await;
    let sentence = Uuid::now_v7();
    let structure = Uuid::now_v7();
    let example = "The cricket stopped chirping.";
    wordlists_support::next::command(
        &f.state,
        actor,
        "POST",
        "/sentences",
        json!({
            "id":sentence,
            "target_language":"en",
            "target_locale":"en-GB",
            "medium_locale":"zh-Hans",
            "variant":{
                "id":Uuid::now_v7(),"locale":"en-GB","level":"A1",
                "content":{"version":2,"text":example,"annotations":[]},
                "translations":[],"metadata":{"register_ids":[],"domain_ids":[],"sources":[]}
            }
        }),
    )
    .await;
    let cricket = wordlists_support::next::published_entry_with_draft(
        &pool,
        "cricket",
        &["蟋蟀"],
        None,
        |draft| {
            draft["grammar_structures"] = json!([{
                "id":structure,"part_of_speech":"noun","sub_pos":draft["senses"][0]["sub_pos"],
                "variants":[{"id":Uuid::now_v7(),"locale":"en",
                    "content":{"version":2,"text":example,"annotations":[]}}]
            }]);
            draft["senses"][0]["sentence_ids"] = json!([sentence]);
            let definition = &mut draft["senses"][0]["definitions"][0];
            definition
                .as_object_mut()
                .unwrap()
                .remove("grammar_unbound");
            definition["grammar_structure_id"] = json!(structure);
        },
    )
    .await;
    let rows = [
        (
            "cricket",
            "蟋蟀",
            "a chirping insect",
            "Creature",
            "Artifact",
        ),
        ("lantern", "灯笼", "portable lamp", "Artifact", "Creature"),
        ("basket", "篮子", "woven container", "Artifact", "Creature"),
        (
            "nozzle",
            "喷嘴",
            "outlet attachment",
            "Artifact",
            "Creature",
        ),
        // A member of the same evidence class must stay out despite shared topic.
        ("hopper", "跳虫", "a jumping animal", "Creature", "Artifact"),
        (
            "trowel",
            "小铲",
            "an excavating tool",
            "Artifact",
            "Creature",
        ),
    ];
    for (word, label, gloss, class, excluded) in rows {
        if word != "cricket" {
            wordlists_support::next::published_entry(&pool, word, &[label]).await;
        }
        sqlx::query(
            "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
             SELECT id,$1,$1,'noun',$2,'unit-fixture' FROM dictionary.datasets WHERE status='active'",
        )
        .bind(word)
        .bind(json!([{"glosses":[gloss],"translations":[{"code":"zh","word":label}]}]))
        .execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO dictionary.multiselect_evidence_senses(spelling,pos,synset,evidence)
             VALUES ($1,'noun',$1,$2)",
        )
        .bind(word)
        .bind(json!({
            "labels":[label],"gloss":gloss,"classes":[class],"excludes":[excluded],
            "near":[],"topic_keys":[if word=="trowel" {"source:test:other"} else {"source:test:same"}]
        }))
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO dictionary.multiselect_evidence_release(revision,manifest) VALUES ('unit-fixture','{}')")
        .execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO dictionary.multiselect_evidence_senses(spelling,pos,synset,evidence)
         VALUES ('trowel','noun','trowel-other',$1)",
    )
    .bind(json!({
        "labels":["拉丁群名"],"gloss":"an animal group","classes":["Creature"],
        "excludes":["Artifact"],"near":[],"topic_keys":["source:test:same"]
    }))
    .execute(&pool)
    .await
    .unwrap();
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[cricket]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut tx = pool.begin().await.unwrap();
    let rows = replay_contextual_single(
        &mut tx,
        &f.auth,
        &[serde_json::from_value(list["id"].clone()).unwrap()],
        &[(cricket, structure)],
    )
    .await
    .unwrap();
    let row = &rows[0];
    assert_eq!(row.prompt, example);
    assert_eq!(row.reason, None);
    assert_eq!(
        row.candidates
            .iter()
            .map(|candidate| (candidate.spelling.as_str(), candidate.outcome))
            .collect::<std::collections::BTreeMap<_, _>>(),
        std::collections::BTreeMap::from([
            ("basket", "selected"),
            ("hopper", "missing_exclusion"),
            ("lantern", "selected"),
            ("nozzle", "selected"),
        ])
    );
    let choice = row.choice.as_ref().unwrap();
    assert_eq!(
        choice
            .content
            .options
            .iter()
            .map(|o| o.candidate.definition.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        ["蟋蟀", "灯笼", "篮子", "喷嘴"].into_iter().collect()
    );
    assert_eq!(
        row.grade_round_trip().unwrap(),
        Some(vec![false, false, false, true])
    );
}
