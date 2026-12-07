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
    let targets: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT e.id,(p.snapshot#>>'{draft,senses,0,id}')::uuid,p.id
         FROM lexicon_next.entries e JOIN learning_source.current_publications c ON c.entry_id=e.id
         JOIN lexicon_next.publications p ON p.id=c.publication_id
         WHERE e.headword IN ('tennis','beetle') ORDER BY e.headword",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(targets.len(), 2);
    let mut plural = wordlists_support::next::form_editor("crickets", "crickets");
    let mut form = plural["pos"][0]["forms"][0].take();
    form["form_type"] = json!("plural");
    let form_id = form["id"].clone();
    wordlists_support::next::republish(&pool, cricket, |draft| {
        draft["grammar_structures"][0]["variants"][0]["content"]["text"] =
            json!("a cricket / crickets");
        for sense in draft["senses"].as_array_mut().unwrap() {
            sense["relations"] =
                json!(targets.iter().map(|(entry, sense, publication)| json!({
                "id":Uuid::now_v7(),"relation":"contrast","target_word_id":entry,
                "target_sense_id":sense,"target_publication_id":publication,"score":"100"
            })).collect::<Vec<_>>());
        }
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
async fn partial_contrast_review_cannot_use_contextual_fallback(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let target = |word: &'static str| {
        let pool = &pool;
        async move {
            sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
                "SELECT e.id,(p.snapshot#>>'{draft,senses,0,id}')::uuid,p.id
                 FROM lexicon_next.entries e
                 JOIN learning_source.current_publications c ON c.entry_id=e.id
                 JOIN lexicon_next.publications p ON p.id=c.publication_id WHERE e.headword=$1",
            )
            .bind(word)
            .fetch_one(pool)
            .await
            .unwrap()
        }
    };
    let (cricket, _, _) = target("cricket").await;
    let (tennis, tennis_sense, tennis_publication) = target("tennis").await;
    let (beetle, beetle_sense, beetle_publication) = target("beetle").await;
    wordlists_support::next::republish(&pool, cricket, |draft| {
        draft["senses"][0]["relations"] = json!([
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":tennis,"target_sense_id":tennis_sense,"target_publication_id":tennis_publication,"score":"100"},
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":beetle,"target_sense_id":beetle_sense,"target_publication_id":beetle_publication,"score":"100"}
        ]);
    }).await;
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list.clone()),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
    // Contrast relations on a different, unbound sense must not make either
    // of the two senses in this structure eligible via semantic fallback.
    wordlists_support::next::republish(&pool, cricket, |draft| {
        let mut other = draft["senses"][0].clone();
        other["id"] = json!(Uuid::now_v7());
        for definition in other["definitions"].as_array_mut().unwrap() {
            definition["id"] = json!(Uuid::now_v7());
            definition
                .as_object_mut()
                .unwrap()
                .remove("grammar_structure_id");
            definition["grammar_unbound"] = json!(true);
        }
        for equivalent in other["equivalents"].as_array_mut().unwrap() {
            equivalent["id"] = json!(Uuid::now_v7());
        }
        for relation in other["relations"].as_array_mut().unwrap() {
            relation["id"] = json!(Uuid::now_v7());
        }
        draft["senses"][0]["relations"] = json!([]);
        draft["senses"].as_array_mut().unwrap().push(other);
    })
    .await;
    let other_sense = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list),
    )
    .await;
    assert_eq!(other_sense["eligible_count"], 0, "{other_sense}");
}

#[sqlx::test]
async fn another_sense_of_a_contrast_target_cannot_use_semantic_fallback(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let lookup = |word: &'static str| {
        let pool = &pool;
        async move {
            sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
                "SELECT e.id,(p.snapshot#>>'{draft,senses,0,id}')::uuid,p.id
                 FROM lexicon_next.entries e JOIN learning_source.current_publications c ON c.entry_id=e.id
                 JOIN lexicon_next.publications p ON p.id=c.publication_id WHERE e.headword=$1",
            ).bind(word).fetch_one(pool).await.unwrap()
        }
    };
    let (cricket, _, _) = lookup("cricket").await;
    let (tennis, _, _) = lookup("tennis").await;
    let (beetle, beetle_sense, beetle_publication) = lookup("beetle").await;
    wordlists_support::next::republish(&pool, tennis, |draft| {
        let mut other = draft["senses"][0].clone();
        other["id"] = json!(Uuid::now_v7());
        for definition in other["definitions"].as_array_mut().unwrap() {
            definition["id"] = json!(Uuid::now_v7());
            definition["text"] = if definition["locale"] == "zh-Hans" {
                json!("球拍训练")
            } else {
                json!("racket training")
            };
        }
        for equivalent in other["equivalents"].as_array_mut().unwrap() {
            equivalent["id"] = json!(Uuid::now_v7());
            equivalent["text"] = json!("球拍训练");
        }
        draft["senses"][0]["level"] = json!("C2");
        for definition in draft["senses"][0]["definitions"].as_array_mut().unwrap() {
            definition["level"] = json!("C2");
        }
        draft["senses"].as_array_mut().unwrap().push(other);
    })
    .await;
    sqlx::query("UPDATE dictionary.entry_contents SET senses=senses || $1::jsonb WHERE source_key='tennis'")
        .bind(json!([{"glosses":["racket training"],"hypernyms":[{"word":"sport"}],"translations":[{"code":"zh","word":"球拍训练"}]}]))
        .execute(&pool).await.unwrap();
    let (_, tennis_sense, tennis_publication) = lookup("tennis").await;
    wordlists_support::next::republish(&pool, cricket, |draft| {
        draft["senses"][0]["relations"] = json!([
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":tennis,"target_sense_id":tennis_sense,"target_publication_id":tennis_publication,"score":"100"},
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":beetle,"target_sense_id":beetle_sense,"target_publication_id":beetle_publication,"score":"100"}
        ]);
        draft["senses"][1]["relations"] = json!([
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":beetle,"target_sense_id":beetle_sense,"target_publication_id":beetle_publication,"score":"100"}
        ]);
    }).await;
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list),
    )
    .await;
    assert_eq!(preview["eligible_count"], 0, "{preview}");
}

#[sqlx::test]
async fn another_source_cannot_lend_unreviewed_contrasts_to_this_question(pool: PgPool) {
    let f = fixture(&pool).await;
    structured_cricket_list(&pool, &f).await;
    let lookup = |word: &'static str| {
        let pool = &pool;
        async move {
            sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
                "SELECT e.id,(p.snapshot#>>'{draft,senses,0,id}')::uuid,p.id
                 FROM lexicon_next.entries e JOIN learning_source.current_publications c ON c.entry_id=e.id
                 JOIN lexicon_next.publications p ON p.id=c.publication_id WHERE e.headword=$1",
            ).bind(word).fetch_one(pool).await.unwrap()
        }
    };
    let (cricket, _, _) = lookup("cricket").await;
    let (tennis, tennis_sense, tennis_publication) = lookup("tennis").await;
    let (beetle, beetle_sense, beetle_publication) = lookup("beetle").await;
    let helper = wordlists_support::next::published_entry(&pool, "helper", &["辅助事物"]).await;
    wordlists_support::next::republish(&pool, helper, |draft| {
        draft["senses"][0]["relations"] = json!([
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":tennis,"target_sense_id":tennis_sense,"target_publication_id":tennis_publication,"score":"100"},
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":beetle,"target_sense_id":beetle_sense,"target_publication_id":beetle_publication,"score":"100"}
        ]);
    }).await;
    let (status, list) = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[cricket, helper]),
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
}

#[sqlx::test]
async fn reviewed_contrasts_supply_wrong_options_for_every_correct_sense(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    sqlx::query(
        "UPDATE dictionary.entry_contents SET senses=(
            SELECT jsonb_agg(sense - 'hypernyms' ORDER BY n)
            FROM jsonb_array_elements(senses) WITH ORDINALITY AS rows(sense,n)
        ) WHERE source_key IN ('cricket','tennis','beetle')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let pool_ref = &pool;
    let lookup = |word: &'static str| async move {
        sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
            "SELECT e.id,(p.snapshot#>>'{draft,senses,0,id}')::uuid,p.id
             FROM lexicon_next.entries e
             JOIN learning_source.current_publications c ON c.entry_id=e.id
             JOIN lexicon_next.publications p ON p.id=c.publication_id
             WHERE e.headword=$1",
        )
        .bind(word)
        .fetch_one(pool_ref)
        .await
        .unwrap()
    };
    let (cricket, cricket_sense, _) = lookup("cricket").await;
    let (tennis, tennis_sense, tennis_publication) = lookup("tennis").await;
    let (beetle, beetle_sense, beetle_publication) = lookup("beetle").await;
    let before = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list.clone()),
    )
    .await;
    assert_eq!(before["eligible_count"], 0, "{before}");
    wordlists_support::next::republish(&pool, cricket, |draft| {
        for sense in draft["senses"].as_array_mut().unwrap().iter_mut().take(1) {
            sense["relations"] = json!([
                {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":tennis,"target_sense_id":tennis_sense,"target_publication_id":tennis_publication,"score":"100"},
                {"id":Uuid::now_v7(),"relation":"antonym","target_word_id":tennis,"target_sense_id":tennis_sense,"score":"100"},
                {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":beetle,"target_sense_id":beetle_sense,"target_publication_id":beetle_publication,"score":"100"}
            ]);
        }
    })
    .await;
    let partial = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list.clone()),
    )
    .await;
    assert_eq!(partial["eligible_count"], 0, "{partial}");
    wordlists_support::next::republish(&pool, cricket, |draft| {
        draft["senses"][1]["relations"] = json!([
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":tennis,"target_sense_id":tennis_sense,"target_publication_id":tennis_publication,"score":"100"},
            {"id":Uuid::now_v7(),"relation":"antonym","target_word_id":tennis,"target_sense_id":tennis_sense,"score":"100"},
            {"id":Uuid::now_v7(),"relation":"contrast","target_word_id":beetle,"target_sense_id":beetle_sense,"target_publication_id":beetle_publication,"score":"100"}
        ]);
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
    input["name"] = json!("人工审核多选");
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
    let q = structured_request(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    let qid: Uuid = serde_json::from_value(q["items"][0]["id"].clone()).unwrap();
    let options: Value = sqlx::query_scalar(
        "SELECT answer_snapshot#>'{multi_select,options}' FROM learning_questions WHERE id=$1",
    )
    .bind(qid)
    .fetch_one(&pool)
    .await
    .unwrap();
    let actual: std::collections::HashSet<_> = options
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (
                o["definition"].as_str().unwrap(),
                o["correct"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            ("板球", true),
            ("蟋蟀", true),
            ("网球", false),
            ("甲虫", false)
        ]
        .into_iter()
        .collect()
    );
    // A later publication of the same target sense is new material: the
    // contrast was reviewed against the previous definition only.
    wordlists_support::next::republish(&pool, tennis, |draft| {
        draft["senses"][0]["definitions"][0]["text"] = json!("改写后的网球释义");
    })
    .await;
    let changed_target = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list.clone()),
    )
    .await;
    assert_eq!(changed_target["eligible_count"], 0, "{changed_target}");
    let actor = wordlists_support::admin(&pool).await;
    let source_path = format!("/entries/{cricket}");
    let current =
        wordlists_support::next::command(&f.state, actor, "GET", &source_path, Value::Null).await;
    let status = wordlists_support::next::command(
        &f.state,
        actor,
        "GET",
        &format!("{source_path}/publication"),
        Value::Null,
    )
    .await;
    let blocked = wordlists_support::next::command(&f.state, actor, "POST", &format!("{source_path}/publication-preview"),
        json!({"base_revision":current["revision"],"base_lifecycle_revision":status["lifecycle_revision"]})).await;
    assert_eq!(blocked["can_publish"], false, "{blocked}");
    wordlists_support::next::republish(&pool, tennis, |draft| {
        draft["senses"][0]["relations"] = json!([{
            "id":Uuid::now_v7(),"relation":"synonym","target_word_id":cricket,
            "target_sense_id":cricket_sense,"score":"100"
        }]);
    })
    .await;
    let no_longer_safe = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        strict_multi_select(list),
    )
    .await;
    assert_eq!(no_longer_safe["eligible_count"], 0, "{no_longer_safe}");
    let reopened = structured_request(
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
        reopened["items"][0]["content_available"], false,
        "{reopened}"
    );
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
        preview["choice"]["unavailable_items"][0]["reason"], "insufficient_correct_options",
        "{preview}"
    );
}
