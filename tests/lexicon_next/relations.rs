use super::*;

#[sqlx::test]
async fn unified_sentence_save_preserves_unnegotiated_relations(pool: PgPool) {
    let actor = admin(&pool, SENTENCE_EDIT).await;
    let state = AppState::for_test(pool);
    let source = entry(&state, actor, "zh-Hans").await;
    let path = format!("/entries/{}", source["id"].as_str().unwrap());
    let mut draft = source["draft"].clone();
    let rows = json!([{"id":Uuid::now_v7(),"relation":"synonym","pending_target_headword":"job","pending_target_gloss":"工作","score":"87.5"}]);
    draft["senses"][0]["relations"] = rows.clone();
    assert_eq!(
        request(
            &state,
            Some(actor),
            "PUT",
            &path,
            json!({"expected_revision":2,"draft":draft}),
            true
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, legacy) = unified_sentence_client(&state, actor, "GET", &path, Value::Null).await;
    assert!(legacy["draft"]["senses"][0].get("relations").is_none());
    let id = Uuid::now_v7();
    let mut draft = legacy["draft"].clone();
    draft["senses"][0]["sentence_ids"] = json!([id]);
    let (status, saved) = unified_sentence_client(&state, actor, "PUT", &path,
        json!({"expected_revision":3,"draft":draft,"sentence_changes":[{"id":id,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":sentence_variant("en-GB","zh-Hans","She has a job.")}]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["sentence_resources"].as_array().unwrap().len(), 1);
    let (_, reloaded) = request(&state, Some(actor), "GET", &path, Value::Null, true).await;
    assert_eq!(reloaded["draft"]["senses"][0]["relations"], rows);
}

async fn request(
    state: &AppState,
    actor: Option<Uuid>,
    method: &str,
    path: &str,
    body: Value,
    negotiated: bool,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(format!("{ROOT}{path}"))
        .header("content-type", "application/json")
        .header("x-tsz-next-medium-ownership", "v1");
    if negotiated {
        req = req.header("x-tsz-next-relations", "v1");
    }
    if let Some(actor) = actor {
        req = req.header(
            "authorization",
            format!(
                "Bearer {}",
                state.admin_token_manager.generate(actor, "admin").unwrap()
            ),
        );
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn contrast_request(
    state: &AppState,
    actor: Uuid,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    super::request(
        state,
        actor,
        method,
        path,
        &body,
        &[
            ("x-tsz-next-medium-ownership", "v1"),
            ("x-tsz-next-relations", "v1"),
            ("x-tsz-next-contrasts", "v1"),
        ],
    )
    .await
}

#[sqlx::test]
async fn retired_contrasts_cannot_be_written_by_an_older_editor(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let target = entry(&state, actor, "zh-Hans").await;
    let source = entry(&state, actor, "zh-Hans").await;
    let path = format!("/entries/{}", source["id"].as_str().unwrap());
    let mut draft = source["draft"].clone();
    draft["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(),
        "relation": "contrast",
        "target_word_id": target["id"],
        "target_sense_id": target["draft"]["senses"][0]["id"],
        "target_publication_id": Uuid::now_v7(),
        "score": "100"
    }]);
    let (status, saved) = contrast_request(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision": 2, "draft": draft}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{saved}");
    let (_, capabilities) =
        contrast_request(&state, actor, "GET", "/capabilities", Value::Null).await;
    assert!(capabilities.get("contrast_relations").is_none());
}

async fn entry(state: &AppState, actor: Uuid, medium: &str) -> Value {
    let (status, created) = request(
        state,
        Some(actor),
        "POST",
        "/entries",
        json!({"target_language":"en", "medium_locale":medium, "kind":"word", "headword":"work"}),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let mut draft = created["draft"].clone();
    draft["senses"] =
        json!([{"id":Uuid::now_v7(),"part_of_speech":"noun","definitions":[],"equivalents":[]}]);
    let (status, saved) = request(
        state,
        Some(actor),
        "PUT",
        &format!("/entries/{}", created["id"].as_str().unwrap()),
        json!({"expected_revision":1,"draft":draft}),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    saved
}

#[sqlx::test]
async fn relations_roundtrip_legacy_preservation_and_reference_protection(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../../migrations/20261115160000_lexicon_next_relations.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261115160000_lexicon_next_relations.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let actor = admin(&pool, EDIT).await;
    let reader = admin(&pool, &["words.access"]).await;
    let state = AppState::for_test(pool.clone());
    let target = entry(&state, actor, "zh-Hans").await;
    let source = entry(&state, actor, "zh-Hans").await;
    let path = format!("/entries/{}", source["id"].as_str().unwrap());
    let mut draft = source["draft"].clone();
    let rows = json!([
        {"id":Uuid::now_v7(),"relation":"synonym","target_word_id":target["id"],"target_sense_id":target["draft"]["senses"][0]["id"],"score":"87.5"},
        {"id":Uuid::now_v7(),"relation":"antonym","pending_target_headword":"leisure","pending_target_gloss":"闲暇","score":"71"},
        {"id":Uuid::now_v7(),"relation":"derivative","pending_target_headword":"worker","pending_target_gloss":"工人","score":"90"}
    ]);
    draft["senses"][0]["relations"] = rows.clone();
    let body = json!({"expected_revision":2,"draft":draft});
    assert_eq!(
        request(&state, None, "PUT", &path, body.clone(), true)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&state, Some(reader), "PUT", &path, body.clone(), true)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&state, Some(actor), "PUT", &path, body.clone(), false)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, saved) = request(&state, Some(actor), "PUT", &path, body, true).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, reloaded) = request(&state, Some(actor), "GET", &path, Value::Null, true).await;
    assert_eq!(reloaded["draft"]["senses"][0]["relations"], rows);
    assert!(
        sqlx::raw_sql(include_str!(
            "../../migrations/20261115160000_lexicon_next_relations.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
    let (_, view) = request(
        &state,
        Some(actor),
        "GET",
        &format!("{path}/view?target_locale=en-GB&medium_locale=zh-Hans"),
        Value::Null,
        true,
    )
    .await;
    assert_eq!(view["senses"][0]["relations"], rows);
    let (_, legacy) = request(&state, Some(actor), "GET", &path, Value::Null, false).await;
    assert!(legacy["draft"]["senses"][0].get("relations").is_none());
    let mut legacy_draft = legacy["draft"].clone();
    legacy_draft["headword"] = json!("job");
    let (status, _) = request(
        &state,
        Some(actor),
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":legacy_draft}),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, reloaded) = request(&state, Some(actor), "GET", &path, Value::Null, true).await;
    assert_eq!(reloaded["draft"]["senses"][0]["relations"], rows);
    let target_path = format!("/entries/{}", target["id"].as_str().unwrap());
    let mut removed = target["draft"].clone();
    removed["senses"] = json!([]);
    assert_eq!(
        request(
            &state,
            Some(actor),
            "PUT",
            &target_path,
            json!({"expected_revision":2,"draft":removed}),
            true
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let archive = json!({"request_id":Uuid::now_v7(),"action":"archive","items":[
        {"entry_id":target["id"],"base_revision":2,"base_lifecycle_revision":1}
    ]});
    // Source's owner can archive with the own-resource permission.
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'words.archive',$1)").bind(actor).execute(&pool).await.unwrap();
    let (status, failure) = request(
        &state,
        Some(actor),
        "POST",
        "/workspace/commands",
        archive,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{failure}");
    let mut cleared = reloaded["draft"].clone();
    cleared["senses"][0]["relations"] = json!([]);
    let (status, _) = request(
        &state,
        Some(actor),
        "PUT",
        &path,
        json!({"expected_revision":4,"draft":cleared}),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        request(
            &state,
            Some(actor),
            "PUT",
            &target_path,
            json!({"expected_revision":2,"draft":removed}),
            true
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, caps) = request(
        &state,
        Some(actor),
        "GET",
        "/capabilities",
        Value::Null,
        true,
    )
    .await;
    assert_eq!(caps["relations"], true);
    let (_, caps) = request(
        &state,
        Some(actor),
        "GET",
        "/capabilities",
        Value::Null,
        false,
    )
    .await;
    assert!(caps.get("relations").is_none());
}

#[sqlx::test]
async fn relations_reject_foreign_targets_duplicate_ids_and_invalid_shapes(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool.clone());
    let source = entry(&state, actor, "zh-Hans").await;
    let foreign = entry(&state, actor, "zh-Hant").await;
    let path = format!("/entries/{}", source["id"].as_str().unwrap());
    let relation = json!({"id":Uuid::now_v7(),"relation":"synonym","pending_target_headword":"work","score":"80"});
    for patch in [
        json!({"target_word_id":foreign["id"],"target_sense_id":foreign["draft"]["senses"][0]["id"],"pending_target_headword":null}),
        json!({"target_word_id":source["id"],"target_sense_id":source["draft"]["senses"][0]["id"],"pending_target_headword":null}),
        json!({"target_word_id":Uuid::now_v7()}),
        json!({"score":"100.1"}),
        json!({"score":"1.001"}),
        json!({"relation":"unknown"}),
        json!({"id":source["draft"]["senses"][0]["id"]}),
    ] {
        let mut row = relation.clone();
        row.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let mut draft = source["draft"].clone();
        draft["senses"][0]["relations"] = json!([row]);
        let (status, response) = request(
            &state,
            Some(actor),
            "PUT",
            &path,
            json!({"expected_revision":2,"draft":draft}),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    }
    for (first, second) in [("work", "WORK"), ("look  up", "look up"), ("it's", "it’s")] {
        for kind in ["synonym", "antonym"] {
            let mut draft = source["draft"].clone();
            draft["senses"][0]["relations"] = json!([
                {"id":Uuid::now_v7(), "relation":kind, "pending_target_headword":first, "score":"80"},
                {"id":Uuid::now_v7(), "relation":kind, "pending_target_headword":second, "score":"60"}
            ]);
            let (status, response) = request(
                &state,
                Some(actor),
                "PUT",
                &path,
                json!({"expected_revision":2,"draft":draft}),
                true,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{kind}: {first} / {second}: {response}"
            );
        }
    }
}

#[sqlx::test]
async fn relation_targets_keep_pairing_and_error_order_across_test_scopes(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool.clone());
    let source = entry(&state, actor, "zh-Hans").await;
    let first = entry(&state, actor, "zh-Hans").await;
    let second = entry(&state, actor, "zh-Hans").await;
    let isolated = entry(&state, actor, "zh-Hans").await;
    sqlx::query("INSERT INTO lexicon_next.test_resource_entries(entry_id, actor_id, run_id) VALUES($1,$2,'isolated-target')")
        .bind(serde_json::from_value::<Uuid>(isolated["id"].clone()).unwrap())
        .bind(actor).execute(&pool).await.unwrap();
    let path = format!("/entries/{}", source["id"].as_str().unwrap());
    let linked = |word: &Value, sense: &Value| {
        json!({
            "id":Uuid::now_v7(), "relation":"derivative", "score":"90",
            "target_word_id":word["id"], "target_sense_id":sense["draft"]["senses"][0]["id"]
        })
    };
    let wrong = linked(&first, &second);
    let scoped = linked(&isolated, &isolated);
    for (rows, expected) in [
        (
            json!([linked(&first, &first), linked(&second, &second), wrong]),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (json!([wrong, scoped]), StatusCode::UNPROCESSABLE_ENTITY),
        (json!([scoped, wrong]), StatusCode::CONFLICT),
    ] {
        let mut draft = source["draft"].clone();
        draft["senses"][0]["relations"] = rows;
        let (status, error) = request(
            &state,
            Some(actor),
            "PUT",
            &path,
            json!({"expected_revision":2,"draft":draft}),
            true,
        )
        .await;
        assert_eq!(status, expected, "{error}");
    }
    let (_, read) = request(&state, Some(actor), "GET", &path, Value::Null, true).await;
    assert_eq!(read, source);
}

#[sqlx::test]
async fn configured_tags_roundtrip(pool: PgPool) {
    let mut permissions = SENTENCE_EDIT.to_vec();
    permissions.extend([
        "lexicon_settings.access",
        "lexicon_settings.edit_taxonomies",
        "lexicon_settings.delete",
    ]);
    let actor = admin(&pool, &permissions).await;
    let state = AppState::for_test(pool.clone());
    let api = |method, path: String, body| {
        let state = state.clone();
        async move { taxonomy_request(&state, Some(actor), method, &path, body, true, true).await }
    };
    let root = "/api/v1/admin/lexicon/taxonomies/tags";
    let mut ids = vec![];
    for name in ["sense", "example", "relation"] {
        let (status, row) = api(
            "POST",
            root.into(),
            json!({"code":name,"name_zh":name,"name_en":name,"sort_order":0}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{row}");
        ids.push(row["id"].as_str().unwrap().to_owned());
    }
    let (status, edited) = api(
        "PATCH",
        format!("{root}/{}", ids[0]),
        json!({"base_revision":1,"name_zh":"重点","name_en":"Focus","sort_order":-1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let (_, list) = api("GET", root.into(), Value::Null).await;
    assert_eq!(list["items"][0]["name_zh"], "重点");
    let (_, catalog) = api("GET", format!("{ROOT}/equivalent-catalog"), Value::Null).await;
    assert_eq!(catalog["tags"].as_array().unwrap().len(), 3);
    assert_eq!(catalog["domains"], json!([]));
    let source = entry(&state, actor, "zh-Hans").await;
    let path = format!("/entries/{}", source["id"].as_str().unwrap());
    let mut draft = source["draft"].clone();
    let rid = Uuid::now_v7();
    let sid = Uuid::now_v7();
    let s = &mut draft["senses"][0];
    s["tag_ids"] = json!([ids[0]]);
    s["relations"] = json!([{"id":rid,"relation":"synonym","pending_target_headword":"job","pending_target_gloss":"工作","score":"87.5"}]);
    s["relation_tags"] = json!([{"relation_id":rid,"tag_ids":[ids[2]]}]);
    s["sentence_ids"] = json!([sid]);
    let mut v = sentence_variant("en-GB", "zh-Hans", "She has a job.");
    v["metadata"] = json!({"register_ids":[],"domain_ids":[],"sources":[],"tag_ids":[ids[1]]});
    let (status,saved)=api("PUT",format!("{ROOT}{path}"),json!({"draft":draft,"expected_revision":2,"sentence_changes":[{"id":sid,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":v}]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, read) = api("GET", format!("{ROOT}{path}"), Value::Null).await;
    for key in ["tag_ids", "relation_tags"] {
        assert_eq!(read["draft"]["senses"][0][key], draft["senses"][0][key]);
    }
    let (_, sentence) = sentence_client_details(
        &state,
        actor,
        "GET",
        &format!("/sentences/{sid}"),
        Value::Null,
        true,
    )
    .await;
    assert_eq!(
        sentence["draft"]["variants"][0]["metadata"]["tag_ids"],
        json!([ids[1]]),
        "{sentence}"
    );
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(
            api(
                "DELETE",
                format!(
                    "{root}/{id}?base_revision={}",
                    if index == 0 { 2 } else { 1 }
                ),
                Value::Null
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
    }
    for revision in [1, 2] {
        if revision == 1 {
            v["metadata"].as_object_mut().unwrap().remove("tag_ids");
        } else {
            v["metadata"]["tag_ids"] = json!([]);
        }
        let (status,response)=api("PUT",format!("{ROOT}/sentences/{sid}"),json!({"expected_revision":revision,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":v})).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let (_, read) = api("GET", format!("{ROOT}/sentences/{sid}"), Value::Null).await;
        assert_eq!(
            read["draft"]["variants"][0]["metadata"]["tag_ids"],
            if revision == 1 {
                json!([ids[1]])
            } else {
                json!([])
            }
        );
    }
    assert_eq!(
        api(
            "DELETE",
            format!("{root}/{}?base_revision=1", ids[1]),
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let domain = equivalent_taxonomy(&pool, "domains", "other").await;
    for invalid in [json!([domain]), json!([ids[0], ids[0]])] {
        draft["senses"][0]["tag_ids"] = invalid;
        assert_eq!(
            api(
                "PUT",
                format!("{ROOT}{path}"),
                json!({"draft":draft,"expected_revision":3})
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let mut bad = read["draft"].clone();
    bad["senses"][0]["relation_tags"][0]["relation_id"] = json!(Uuid::now_v7());
    assert_eq!(
        api(
            "PUT",
            format!("{ROOT}{path}"),
            json!({"draft":bad,"expected_revision":3})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut legacy = read["draft"].clone();
    for key in ["tag_ids", "relation_tags"] {
        legacy["senses"][0].as_object_mut().unwrap().remove(key);
    }
    let (status, result) = api(
        "PUT",
        format!("{ROOT}{path}"),
        json!({"draft":legacy,"expected_revision":3}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, preserved) = api("GET", format!("{ROOT}{path}"), Value::Null).await;
    for key in ["tag_ids", "relation_tags"] {
        assert_eq!(
            preserved["draft"]["senses"][0][key],
            read["draft"]["senses"][0][key]
        );
    }
    draft["senses"][0]["tag_ids"] = json!([]);
    draft["senses"][0]["relation_tags"] = json!([]);
    let (status, result) = api(
        "PUT",
        format!("{ROOT}{path}"),
        json!({"draft":draft,"expected_revision":4}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, read) = api("GET", format!("{ROOT}{path}"), Value::Null).await;
    for key in ["tag_ids", "relation_tags"] {
        assert_eq!(read["draft"]["senses"][0][key], json!([]));
    }
}
