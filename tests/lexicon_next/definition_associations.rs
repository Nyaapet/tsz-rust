use super::*;

async fn publisher(pool: &PgPool) -> Uuid {
    let mut permissions = PUBLISH.to_vec();
    permissions.push("words.associate");
    admin(pool, &permissions).await
}

#[sqlx::test]
async fn definition_association_matches_are_kind_scoped_and_do_not_grant_creation_access(
    pool: PgPool,
) {
    let writer = admin(&pool, EDIT).await;
    let reader = admin(&pool, &["words.access"]).await;
    let state = AppState::for_test(pool);
    for kind in ["word", "phrase"] {
        let (status, entry) = call(
            &state,
            Some(writer),
            "POST",
            "/entries",
            json!({"target_language":"en","headword":"dress up","kind":kind}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{entry}");
    }
    let query = json!({"target_language":"en","surface":"dress up","medium_locale":"zh-Hans","page_size":1});
    for kind in ["word", "phrase"] {
        let (status, matched) = request(
            &state,
            reader,
            "POST",
            "/entry-matches",
            &query,
            &[
                ("x-tsz-next-association-match", kind),
                ("x-tsz-next-component-match", "v1"),
                ("x-tsz-next-annotation-rule", "v1"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{matched}");
        assert_eq!(matched["items"][0]["kind"], kind, "{matched}");
        assert_eq!(matched["pagination"]["total"], 1, "{matched}");
        assert!(matched.get("annotation_items").is_none());
    }
    let (status, matched) = request(
        &state,
        reader,
        "POST",
        "/entry-matches",
        &query,
        &[("x-tsz-next-association-match", "phrase")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{matched}");
    assert_eq!(
        request(&state, reader, "POST", "/entry-matches", &query, &[])
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &state,
            reader,
            "POST",
            "/entry-matches",
            &query,
            &[("x-tsz-next-association-match", "other")]
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[sqlx::test]
async fn definition_associations_require_joint_negotiation_and_preserve_hidden_links(pool: PgPool) {
    let actor = publisher(&pool).await;
    let reader = admin(&pool, &["words.access"]).await;
    let state = AppState::for_test(pool.clone());
    let (path, entry) = fixture(&state, &pool, actor).await;
    let headers = &[
        ("x-tsz-next-definitions", "v1"),
        ("x-tsz-next-definition-associations", "v1"),
    ];
    for legacy in [&headers[..1], &headers[1..], &[]] {
        let (_, caps) = request(&state, actor, "GET", "/capabilities", &Value::Null, legacy).await;
        assert!(caps.get("definition_associations").is_none());
    }
    let (_, caps) = request(&state, actor, "GET", "/capabilities", &Value::Null, headers).await;
    assert_eq!(caps["definition_associations"], true);
    let links = json!([{
        "id":Uuid::now_v7(),"source_dialect":"uk",
        "source_segments":[{"start":0,"end":5,"surface":"dress"},{"start":11,"end":13,"surface":"up"}],
        "target":{"state":"pending","kind":"phrase","headword":"dress up","gloss":"打扮"}
    }]);
    let mut draft = entry["draft"].clone();
    let row = &mut draft["senses"][0]["definitions"][0];
    row["text"] = json!("dress them up");
    row["associations"] = links.clone();
    let payload = json!({"expected_revision":2,"draft":draft});
    let (status, _) = full_call(&state, actor, "PUT", &path, payload.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let fresh_path = format!("{path}?definition-associations");
    let (status, _) = full_call(&state, reader, "PUT", &fresh_path, payload.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, saved) = full_call(&state, actor, "PUT", &fresh_path, payload).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["draft"]["senses"][0]["definitions"][0]["associations"],
        links
    );
    let pending = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(pending["can_publish"], false, "{pending}");
    assert!(
        pending["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["field"] == "associations")
    );
    let (_, view) = request(
        &state,
        reader,
        "GET",
        &format!("{path}/view?target_locale=en-GB&medium_locale=zh-Hans"),
        &Value::Null,
        headers,
    )
    .await;
    assert_eq!(
        view["senses"][0]["target_definitions"][0]["associations"],
        links
    );
    let (_, legacy) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert!(
        legacy["draft"]["senses"][0]["definitions"][0]
            .get("associations")
            .is_none()
    );
    for change in ["text", "locale", "remove"] {
        let mut draft = legacy["draft"].clone();
        let rows = draft["senses"][0]["definitions"].as_array_mut().unwrap();
        match change {
            "text" => rows[0]["text"] = json!("dress him up"),
            "locale" => rows[0]["locale"] = json!("en"),
            _ => {
                rows.remove(0);
            }
        }
        let (status, error) = full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":3,"draft":draft}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{change} {error}");
    }
    let mut draft = legacy["draft"].clone();
    draft["senses"][0]["definitions"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, fresh) = full_call(&state, reader, "GET", &fresh_path, Value::Null).await;
    assert_eq!(
        fresh["draft"]["senses"][0]["definitions"][1]["associations"],
        links
    );
    assert!(
        fresh["draft"]["senses"][0]["definitions"][0]
            .get("associations")
            .is_none()
    );
    let mut draft = fresh["draft"].clone();
    draft["senses"][0]["definitions"][1]["associations"] = json!([]);
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &fresh_path,
        json!({"expected_revision":4,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, read) = full_call(&state, actor, "GET", &fresh_path, Value::Null).await;
    assert_eq!(
        read["draft"]["senses"][0]["definitions"][1]["associations"],
        json!([])
    );
}

#[sqlx::test]
async fn definition_association_targets_are_checked_and_frozen_with_the_publication(pool: PgPool) {
    let actor = publisher(&pool).await;
    let state = AppState::for_test(pool.clone());
    let (target_path, target) = fixture(&state, &pool, actor).await;
    let (path, source) = fixture(&state, &pool, actor).await;
    let fresh_path = format!("{path}?definition-associations");
    let pos = &target["draft"]["form_editor"]["pos"][0];
    let form = &pos["forms"][0];
    let mut draft = source["draft"].clone();
    let row = &mut draft["senses"][0]["definitions"][1];
    row["associations"] = json!([{
        "id":Uuid::now_v7(), "source_dialect":"us",
        "source_segments":[{"start":4,"end":10,"surface":"center"}],
        "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":target["id"],
            "target_pos_id":pos["pos_id"],"target_base_form_id":form["id"],"target_form_id":form["id"],
            "target_variant_id":form["regional_bindings"]["us"]["id"],
            "target_sense_id":target["draft"]["senses"][0]["id"],"target_dialect":"us"}
    }]);
    for (key, value) in [
        ("target_source", json!("v3")),
        ("target_entry_id", source["id"].clone()),
        ("target_pos_id", json!(Uuid::now_v7())),
        ("target_form_id", json!(Uuid::now_v7())),
        ("target_base_form_id", json!(Uuid::now_v7())),
        (
            "target_variant_id",
            form["regional_bindings"]["uk"]["id"].clone(),
        ),
        (
            "target_sense_id",
            source["draft"]["senses"][0]["id"].clone(),
        ),
        ("target_dialect", json!("uk")),
        ("target_publication_id", json!(Uuid::now_v7())),
    ] {
        let mut invalid = draft.clone();
        invalid["senses"][0]["definitions"][1]["associations"][0]["target"][key] = value;
        let (status, error) = full_call(
            &state,
            actor,
            "PUT",
            &fresh_path,
            json!({"expected_revision":2,"draft":invalid}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}: {error}");
    }
    let target_id: Uuid = serde_json::from_value(target["id"].clone()).unwrap();
    let run = format!("definition-{}", Uuid::now_v7());
    sqlx::query("INSERT INTO lexicon_next.test_resource_runs(run_id,actor_id) VALUES($1,$2)")
        .bind(&run)
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO lexicon_next.test_resource_entries(run_id,entry_id,actor_id) VALUES($1,$2,$3)",
    )
    .bind(&run)
    .bind(target_id)
    .bind(actor)
    .execute(&pool)
    .await
    .unwrap();
    let (status, error) = full_call(
        &state,
        actor,
        "PUT",
        &fresh_path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    sqlx::query("DELETE FROM lexicon_next.test_resource_entries WHERE entry_id=$1 AND run_id=$2")
        .bind(target_id)
        .bind(&run)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM lexicon_next.test_resource_runs WHERE run_id=$1")
        .bind(&run)
        .execute(&pool)
        .await
        .unwrap();
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &fresh_path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let blocked = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(blocked["can_publish"], false, "{blocked}");
    assert!(
        blocked["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |issue| issue["node_id"] == draft["senses"][0]["definitions"][1]["id"]
                    && issue["field"] == "associations"
            )
    );
    let (status, _) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&blocked),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let preview = checked(&state, actor, &target_path, 2, 1).await;
    let (status, published_target) = full_call(
        &state,
        actor,
        "POST",
        &format!("{target_path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published_target}");
    let preview = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    let request = command(&preview);
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications?definition-associations"),
        request.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let frozen = &published["snapshot"]["draft"]["senses"][0]["definitions"][1]["associations"][0];
    assert_eq!(
        frozen["target"]["target_publication_id"],
        published_target["id"]
    );
    let (status, replay) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        request,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["id"], published["id"]);
    assert!(
        replay["snapshot"]["draft"]["senses"][0]["definitions"][1]
            .get("associations")
            .is_none()
    );
    let (_, live) = full_call(&state, actor, "GET", &fresh_path, Value::Null).await;
    assert_eq!(
        live["draft"]["senses"][0]["definitions"][1]["associations"],
        draft["senses"][0]["definitions"][1]["associations"]
    );
    let (_, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication?definition-associations"),
        Value::Null,
    )
    .await;
    assert_eq!(
        &read["current"]["snapshot"]["draft"]["senses"][0]["definitions"][1]["associations"][0],
        frozen
    );
    // The publication keeps the link even when the draft has since removed it.
    draft["senses"][0]["definitions"][1]["associations"] = json!([]);
    let (status, latest) = full_call(
        &state,
        actor,
        "PUT",
        &fresh_path,
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    for (action, entries, expected) in [
        ("archive", vec![(&target, 2)], StatusCode::CONFLICT),
        ("archive", vec![(&latest, 2), (&target, 2)], StatusCode::OK),
        ("restore", vec![(&latest, 3)], StatusCode::CONFLICT),
        ("restore", vec![(&target, 3), (&latest, 3)], StatusCode::OK),
    ] {
        let (status, result) = full_call(
            &state,
            actor,
            "POST",
            "/workspace/commands",
            list_command(action, &entries),
        )
        .await;
        assert_eq!(status, expected, "{action} {result}");
    }
}

#[sqlx::test]
async fn definition_association_phrase_rechecks_the_selected_form_and_sense(pool: PgPool) {
    let actor = publisher(&pool).await;
    let state = AppState::for_test(pool.clone());
    let (path, entry) = fixture(&state, &pool, actor).await;
    let (status, phrase) = full_call(
        &state,
        actor,
        "POST",
        "/entries",
        json!({
            "target_language":"en","medium_locale":"zh-Hans","kind":"phrase","headword":"dress up"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{phrase}");
    sqlx::query("INSERT INTO catalog.parts_of_speech(id,code,kind,name_zh,name_en,abbreviation,short_name_zh,full_name_en) VALUES($1,'phrase_verbal_constituent','phrase','动词性成分','Verbal constituent','V','动词性成分','Verbal constituent')").bind(Uuid::now_v7()).execute(&pool).await.unwrap();
    let mut editor = wordlists_support::next::form_editor("dress up", "dress up");
    editor["pos"][0]["pos"] = json!("phrase_verbal_constituent");
    let phrase_path = format!("/entries/{}", phrase["id"].as_str().unwrap());
    let mut target = phrase["draft"].clone();
    target["form_editor"] = editor.clone();
    target["senses"] = json!([{"id":Uuid::now_v7(),"part_of_speech":"phrase_verbal_constituent","definitions":[],"equivalents":[]}]);
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &phrase_path,
        json!({"expected_revision":1,"draft":target}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let pos = &editor["pos"][0];
    let form = &pos["forms"][0];
    let mut draft = entry["draft"].clone();
    let row = &mut draft["senses"][0]["definitions"][0];
    row["text"] = json!("dress them up");
    row["associations"] = json!([{
        "id":Uuid::now_v7(),"source_dialect":"uk",
        "source_segments":[{"start":0,"end":5,"surface":"dress"},{"start":11,"end":13,"surface":"up"}],
        "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":phrase["id"],
            "target_pos_id":pos["pos_id"],"target_base_form_id":form["id"],"target_form_id":form["id"],
            "target_variant_id":form["regional_bindings"]["uk"]["id"],"target_dialect":"uk",
            "target_sense_id":target["senses"][0]["id"]}
    }]);
    let legacy_path = path;
    let path = format!("{legacy_path}?definition-associations");
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, read) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(
        read["draft"]["senses"][0]["definitions"][0]["associations"],
        draft["senses"][0]["definitions"][0]["associations"]
    );
    target["senses"][0]["id"] = json!(Uuid::now_v7());
    let (status, changed) = full_call(
        &state,
        actor,
        "PUT",
        &phrase_path,
        json!({"expected_revision":2,"draft":target}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let mut changed_link = draft.clone();
    changed_link["senses"][0]["definitions"][0]["associations"][0]["target"]["target_sense_id"] =
        json!(Uuid::now_v7());
    let (status, error) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":changed_link}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");

    let mut modern_draft = draft.clone();
    modern_draft["senses"][0]["definitions"][2]["text"] = json!("新版保存中文说明");
    let (status, updated) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":modern_draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(
        updated["draft"]["senses"][0]["definitions"][2]["text"],
        "新版保存中文说明"
    );
    assert_eq!(
        updated["draft"]["senses"][0]["definitions"][0]["associations"],
        draft["senses"][0]["definitions"][0]["associations"]
    );

    let (_, legacy) = full_call(&state, actor, "GET", &legacy_path, Value::Null).await;
    let mut legacy_draft = legacy["draft"].clone();
    legacy_draft["senses"][0]["definitions"][2]["text"] = json!("新的中文说明");
    let (status, updated) = full_call(
        &state,
        actor,
        "PUT",
        &legacy_path,
        json!({"expected_revision":4,"draft":legacy_draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (_, fresh) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(
        fresh["draft"]["senses"][0]["definitions"][0]["associations"],
        draft["senses"][0]["definitions"][0]["associations"]
    );
    let blocked = checked(&state, actor, &legacy_path, 5, 1).await;
    assert_eq!(blocked["can_publish"], false, "{blocked}");
    assert!(
        blocked["issues"].as_array().unwrap().iter().any(|issue| {
            issue["field"] == "associations"
                && issue["node_id"] == draft["senses"][0]["definitions"][0]["id"]
        }),
        "{blocked}"
    );
}

#[sqlx::test]
async fn permissions_are_independent_of_text_edits(pool: PgPool) {
    let owner = publisher(&pool).await;
    let editor = admin(&pool, &["words.access", "words.edit", "words.edit_others"]).await;
    let state = AppState::for_test(pool.clone());
    let (path, entry) = fixture(&state, &pool, owner).await;
    let path = format!("{path}?definition-associations");
    let mut draft = entry["draft"].clone();
    draft["senses"][0]["definitions"][0]["associations"] = json!([
        {"id":Uuid::now_v7(),"source_dialect":"uk","source_segments":[{"start":0,"end":3,"surface":"the"}],"target":{"state":"pending","kind":"word","headword":"the"}},
        {"id":Uuid::now_v7(),"source_dialect":"uk","source_segments":[{"start":4,"end":10,"surface":"middle"}],"target":{"state":"pending","kind":"word","headword":"middle"}}
    ]);
    let payload = json!({"expected_revision":2,"draft":draft});
    let (status, _) = full_call(&state, editor, "PUT", &path, payload.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, saved) = full_call(&state, owner, "PUT", &path, payload).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    for action in ["change", "clear", "delete"] {
        let mut invalid = draft.clone();
        let rows = invalid["senses"][0]["definitions"].as_array_mut().unwrap();
        match action {
            "change" => rows[0]["associations"][0]["target"]["gloss"] = json!("中间"),
            "clear" => rows[0]["associations"] = json!([]),
            _ => {
                rows.remove(0);
            }
        }
        let (status, _) = full_call(
            &state,
            editor,
            "PUT",
            &path,
            json!({"expected_revision":3,"draft":invalid}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{action}");
    }
    let row = &mut draft["senses"][0]["definitions"][0];
    row["associations"].as_array_mut().unwrap().reverse();
    row["content"] = json!({"version":2,"text":row["text"],"annotations":[{"type":"pause","at":3,"duration_ms":200}]});
    let (status, saved) = full_call(
        &state,
        editor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["draft"]["senses"][0]["definitions"][0]["associations"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[sqlx::test]
async fn rejects_an_unbound_dedicated_base(pool: PgPool) {
    let actor = publisher(&pool).await;
    let state = AppState::for_test(pool.clone());
    let (path, entry) = fixture(&state, &pool, actor).await;
    let mut draft = entry["draft"].clone();
    let mut other = wordlists_support::next::form_editor("reserve", "reserve");
    other["pos"][0]["form_groups"][0]["scope"] = json!("dedicated");
    let pos = &draft["form_editor"]["pos"][0];
    let form = &pos["forms"][0];
    let links = json!([{
        "id":Uuid::now_v7(),"source_dialect":"us",
        "source_segments":[{"start":4,"end":10,"surface":"center"}],
        "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":entry["id"],
            "target_pos_id":pos["pos_id"],"target_base_form_id":other["pos"][0]["forms"][0]["id"],
            "target_form_id":form["id"],"target_variant_id":form["regional_bindings"]["us"]["id"],
            "target_sense_id":draft["senses"][0]["id"],"target_dialect":"us"}
    }]);
    draft["form_editor"]["contents"]
        .as_array_mut()
        .unwrap()
        .push(other["contents"][0].take());
    for field in ["forms", "form_groups"] {
        draft["form_editor"]["pos"][0][field]
            .as_array_mut()
            .unwrap()
            .push(other["pos"][0][field][0].take());
    }
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    draft["senses"][0]["definitions"][1]["associations"] = links;
    let (status, error) = full_call(
        &state,
        actor,
        "PUT",
        &format!("{path}?definition-associations"),
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
}

#[sqlx::test]
async fn definition_association_fallback_ends_when_the_form_group_gets_its_own_base(pool: PgPool) {
    let actor = publisher(&pool).await;
    let state = AppState::for_test(pool.clone());
    let (path, entry) = fixture(&state, &pool, actor).await;
    let path = format!("{path}?definition-associations");
    let mut draft = entry["draft"].clone();
    let mut plural = wordlists_support::next::form_editor("centres", "centers");
    plural["pos"][0]["forms"][0]["form_type"] = json!("plural");
    let pos = &draft["form_editor"]["pos"][0];
    let form = &plural["pos"][0]["forms"][0];
    let link = json!({
        "id":Uuid::now_v7(),"source_dialect":"us",
        "source_segments":[{"start":0,"end":7,"surface":"centers"}],
        "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":entry["id"],
            "target_pos_id":pos["pos_id"],"target_base_form_id":pos["forms"][0]["id"],
            "target_form_id":form["id"],"target_variant_id":form["regional_bindings"]["us"]["id"],
            "target_sense_id":draft["senses"][0]["id"],"target_dialect":"us"}
    });
    let row = &mut draft["senses"][0]["definitions"][1];
    row["text"] = json!("centers");
    row["associations"] = json!([link]);
    let editor = &mut draft["form_editor"];
    editor["contents"]
        .as_array_mut()
        .unwrap()
        .push(plural["contents"][0].take());
    for field in ["forms", "form_groups"] {
        editor["pos"][0][field]
            .as_array_mut()
            .unwrap()
            .push(plural["pos"][0][field][0].take());
    }
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut draft = saved["draft"].clone();
    let mut base = wordlists_support::next::form_editor("hub", "hub");
    let base_id = base["pos"][0]["forms"][0]["id"].clone();
    let editor = &mut draft["form_editor"];
    editor["contents"]
        .as_array_mut()
        .unwrap()
        .push(base["contents"][0].take());
    let pos = &mut editor["pos"][0];
    pos["forms"]
        .as_array_mut()
        .unwrap()
        .push(base["pos"][0]["forms"][0].take());
    pos["form_groups"][1]["members"]
        .as_array_mut()
        .unwrap()
        .push(base["pos"][0]["form_groups"][0]["members"][0].take());
    let (status, _) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    draft["senses"][0]["definitions"][1]["associations"][0]["target"]["target_base_form_id"] =
        base_id;
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
}
