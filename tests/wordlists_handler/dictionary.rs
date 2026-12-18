use super::*;
use axum::{
    body::Body,
    http::{Request, header},
};
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

#[sqlx::test]
async fn lookup_separates_exact_prefix_and_contains(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let exact = full_entry(&pool, "apple").await;
    let prefix = entry(&pool, "applesauce").await;
    let contains = entry(&pool, "pineapple").await;
    let (status, body) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"apple"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "exact");
    assert_eq!(body["exact_groups"][0]["entry_id"], exact.to_string());
    assert!(body["exact_groups"].as_array().unwrap().iter().all(|item| {
        item["entry_id"] != prefix.to_string() && item["entry_id"] != contains.to_string()
    }));
    let (_, unsupported) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"银行"}),
    )
    .await;
    assert_eq!(unsupported["outcome"], "unsupported");
}

#[sqlx::test]
async fn lookup_feedback_is_idempotent_per_user_and_rejects_key_reuse(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let body = json!({
        "category": "missing_word",
        "term": "apple",
        "idempotency_key": Uuid::new_v4()
    });
    let first = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/feedback",
        body.clone(),
    )
    .await;
    assert_eq!(first.0, StatusCode::ACCEPTED, "{}", first.1);
    let retry = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/feedback",
        body.clone(),
    )
    .await;
    assert_eq!(retry, first);
    let mut changed = body;
    changed["term"] = json!("pear");
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            "/api/v1/dictionary/feedback",
            changed
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[sqlx::test]
async fn lookup_keeps_contains_separate_and_recovers_surrounding_punctuation(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let _exact = full_entry(&pool, "apple").await;
    let contains = entry(&pool, "pineapple").await;
    let quoted = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"\"apple\""}),
    )
    .await;
    assert_eq!(quoted.1["outcome"], "exact", "{}", quoted.1);
    let normal = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"apple","group":"all"}),
    )
    .await;
    assert_eq!(normal.1["related"], json!([]));
    assert_eq!(normal.1["has_related"], true);
    let expanded = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"apple","group":"contains","page":1,"page_size":1}),
    )
    .await;
    assert_eq!(expanded.1["related"][0]["entry_id"], contains.to_string());
    let short = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"ap","group":"contains"}),
    )
    .await;
    assert_eq!(short.1["related"], json!([]));
}

#[sqlx::test]
async fn lookup_issue_queue_requires_revision_and_hides_reporters(pool: PgPool) {
    let (state, student) = setup_bound(&pool).await;
    let receipt = call(
        &state,
        &student,
        "POST",
        "/api/v1/dictionary/feedback",
        json!({
            "category":"missing_word","term":"apple","idempotency_key":Uuid::new_v4()
        }),
    )
    .await;
    assert_eq!(receipt.0, StatusCode::ACCEPTED, "{}", receipt.1);
    let actor = admin(&pool).await;
    let path = "/api/v1/admin/lexicon-next/lookup-issues";
    let (status, page) = admin_call(&state, actor, "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(!page.to_string().contains(&student.subject.to_string()));
    let issue = &page["items"][0];
    let issue_path = format!("{path}/{}", issue["id"].as_str().unwrap());
    let change = json!({"expected_revision":1,"status":"in_progress","reason":"开始核查"});
    assert_eq!(
        admin_call(&state, actor, "PATCH", &issue_path, change.clone())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        admin_call(&state, actor, "PATCH", &issue_path, change)
            .await
            .0,
        StatusCode::CONFLICT
    );
}

#[sqlx::test]
async fn lookup_feedback_checks_target_against_current_public_senses(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let entry_id = full_entry(&pool, "apple").await;
    let (_, entry) = call(
        &state,
        &auth,
        "GET",
        &format!("/api/v1/dictionary/entries/{entry_id}"),
        Value::Null,
    )
    .await;
    let sense = &entry["content"]["pos"][0]["senses"][0];
    let request = json!({"category":"definition","idempotency_key":Uuid::new_v4(),
        "entry_id":entry_id,"publication_id":entry["content"]["publication_id"],"target_id":sense["id"]});
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            "/api/v1/dictionary/feedback",
            request.clone()
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let mut invalid = request;
    invalid["idempotency_key"] = json!(Uuid::new_v4());
    invalid["target_id"] = sense["definitions"][0]["id"].clone();
    assert_eq!(
        call(
            &state,
            &auth,
            "POST",
            "/api/v1/dictionary/feedback",
            invalid
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn lookup_feedback_counts_daily_unique_reporters_and_reopens_resolved(pool: PgPool) {
    let (state, student) = setup_bound(&pool).await;
    let (_, another) = setup_bound(&pool).await;
    let entry_id = full_entry(&pool, "apple").await;
    let (_, detail) = call(
        &state,
        &student,
        "GET",
        &format!("/api/v1/dictionary/entries/{entry_id}"),
        Value::Null,
    )
    .await;
    for user in [&student, &student, &another] {
        let response = call(
            &state,
            user,
            "POST",
            "/api/v1/dictionary/feedback",
            json!({"category":"missing_word","term":"apple","idempotency_key":Uuid::new_v4()}),
        )
        .await;
        assert_eq!(response.0, StatusCode::ACCEPTED, "{}", response.1);
    }
    let actor = admin(&pool).await;
    let path = "/api/v1/admin/lexicon-next/lookup-issues";
    let (_, page) = admin_call(&state, actor, "GET", path, Value::Null).await;
    assert_eq!(page["items"][0]["report_count"], 2);
    let issue_path = format!("{path}/{}", page["items"][0]["id"].as_str().unwrap());
    let resolved = admin_call(
        &state,
        actor,
        "PATCH",
        &issue_path,
        json!({
            "expected_revision":1,"status":"resolved","reason":"已回查",
            "publication_id":detail["content"]["publication_id"]
        }),
    )
    .await;
    assert_eq!(resolved.0, StatusCode::OK, "{}", resolved.1);
    assert_eq!(
        resolved.1["resolution_publication_id"],
        detail["content"]["publication_id"]
    );
    let rereported = call(
        &state,
        &student,
        "POST",
        "/api/v1/dictionary/feedback",
        json!({"category":"missing_word","term":"apple","idempotency_key":Uuid::new_v4()}),
    )
    .await;
    assert_eq!(rereported.0, StatusCode::ACCEPTED, "{}", rereported.1);
    let (_, page) = admin_call(&state, actor, "GET", path, Value::Null).await;
    assert_eq!(page["items"][0]["status"], "pending");
    assert!(page["items"][0]["resolution_publication_id"].is_null());
    assert!(page["items"][0]["verified_at"].is_null());
    assert_eq!(page["items"][0]["report_count"], 2);
}

#[sqlx::test]
async fn rejected_issue_reopens_only_for_a_new_report(pool: PgPool) {
    let (state, student) = setup_bound(&pool).await;
    let original =
        json!({"category":"missing_word","term":"apple","idempotency_key":Uuid::new_v4()});
    let first = call(
        &state,
        &student,
        "POST",
        "/api/v1/dictionary/feedback",
        original.clone(),
    )
    .await;
    assert_eq!(first.0, StatusCode::ACCEPTED);
    let actor = admin(&pool).await;
    let path = "/api/v1/admin/lexicon-next/lookup-issues";
    let (_, page) = admin_call(&state, actor, "GET", path, Value::Null).await;
    let issue_path = format!("{path}/{}", page["items"][0]["id"].as_str().unwrap());
    let rejected = admin_call(
        &state,
        actor,
        "PATCH",
        &issue_path,
        json!({"expected_revision":1,"status":"rejected","reason":"暂不收录"}),
    )
    .await;
    assert_eq!(rejected.0, StatusCode::OK);
    assert_eq!(
        call(
            &state,
            &student,
            "POST",
            "/api/v1/dictionary/feedback",
            original
        )
        .await,
        first
    );
    let (_, still_rejected) = admin_call(&state, actor, "GET", path, Value::Null).await;
    assert_eq!(still_rejected["items"][0]["status"], "rejected");
    let fresh = call(
        &state,
        &student,
        "POST",
        "/api/v1/dictionary/feedback",
        json!({"category":"missing_word","term":"apple","idempotency_key":Uuid::new_v4()}),
    )
    .await;
    assert_eq!(fresh.0, StatusCode::ACCEPTED);
    let (_, reopened) = admin_call(&state, actor, "GET", path, Value::Null).await;
    assert_eq!(reopened["items"][0]["status"], "pending");
    assert!(reopened["items"][0]["reason"].is_null());
}

#[sqlx::test]
async fn lookup_uses_snapshot_index_when_learning_projection_is_missing(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let entry_id = wordlists_support::next::published_entry_with_alias(
        &pool,
        "color",
        &["颜色"],
        Some("colour"),
    )
    .await;
    let publication_id: Uuid = sqlx::query_scalar(
        "SELECT publication_id FROM lexicon_next.dictionary_publications WHERE entry_id=$1",
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM learning_source.next_surfaces WHERE publication_id=$1")
        .bind(publication_id)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"colour"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["exact_groups"][0]["entry_id"], entry_id.to_string());
    assert!(
        body["exact_groups"][0]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "regional")
    );
}

#[sqlx::test]
async fn lookup_only_suggests_reviewed_spelling_when_no_exact_match(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    for (misspelling, headword) in [
        ("aple", "apple"),
        ("freind", "friend"),
        ("tomorow", "tomorrow"),
        ("beutiful", "beautiful"),
        ("studnet", "student"),
    ] {
        let target = entry(&pool, headword).await;
        let (status, result) = call(
            &state,
            &auth,
            "POST",
            "/api/v1/dictionary/lookup",
            json!({"q":misspelling}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["outcome"], "suggested");
        assert_eq!(result["suggestions"][0]["kind"], "correction");
        assert_eq!(
            result["suggestions"][0]["candidate"]["entry_id"],
            target.to_string()
        );
    }
    let legitimate = entry(&pool, "aple").await;
    let (_, result) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"aple"}),
    )
    .await;
    assert_eq!(result["outcome"], "exact");
    assert_eq!(
        result["exact_groups"][0]["entry_id"],
        legitimate.to_string()
    );
    assert_eq!(result["suggestions"], json!([]));
}

#[sqlx::test]
async fn dictionary_requires_login_and_reads_only_current_publications(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let apple = full_entry(&pool, "apple").await;

    let other = entry(&pool, "pineapple").await;
    let hidden = entry(&pool, "apple-hidden").await;
    sqlx::query("UPDATE lexicon_next.entries SET status='archived' WHERE id=$1")
        .bind(hidden)
        .execute(&pool)
        .await
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/v1/dictionary?q=apple")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let (status, body) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/dictionary?q=APPLE&page_size=1",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pagination"]["total"], 2);
    assert_eq!(body["items"][0]["content"]["entry_id"], apple.to_string());
    assert!(body["items"][0]["content"]["pos"][0]["forms"].is_array());
    let rendered = body.to_string();
    for secret in [
        "ADMIN PRIVATE",
        "PRIVATE ACTUAL",
        "created_by",
        "detection_snapshot",
        "synthesis",
        "object_key",
    ] {
        assert!(!rendered.contains(secret), "leaked {secret}");
    }
    let (_, second) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/dictionary?q=apple&page_size=1&page=2",
        Value::Null,
    )
    .await;
    assert_eq!(second["items"][0]["content"]["entry_id"], other.to_string());
    for q in ["", "?q=", "?q=apple&page=0", "?q=apple&page_size=101"] {
        assert_eq!(
            call(
                &state,
                &auth,
                "GET",
                &format!("/api/v1/dictionary{q}"),
                Value::Null
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let path = format!("/api/v1/dictionary/entries/{apple}");
    assert_eq!(
        call(&state, &auth, "GET", &path, Value::Null).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary/entries/{hidden}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE lexicon_next.entries SET status='draft' WHERE id=$1")
        .bind(apple)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&state, &auth, "GET", &path, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, after) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/dictionary?q=apple",
        Value::Null,
    )
    .await;
    assert_eq!(after["pagination"]["total"], 1);
    assert_eq!(
        call(
            &state,
            &auth,
            "GET",
            &format!(
                "/api/v1/dictionary/entries/{other}/audio/{}",
                Uuid::now_v7()
            ),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn dictionary_ranks_exact_headword_before_paginating(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let advantage = entry(&pool, "advantage").await;
    let agency = entry(&pool, "agency").await;
    let age = entry(&pool, "age").await;

    for (page, expected) in [(1, age), (2, advantage), (3, agency)] {
        let (status, body) = call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary?q=AGE&page_size=1&page={page}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["pagination"]["total"], 3);
        assert_eq!(
            body["items"][0]["content"]["entry_id"],
            json!(expected),
            "page {page}"
        );
    }
}

#[sqlx::test]
async fn dictionary_ranks_exact_alternate_spelling_before_partial_matches(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let partial = entry(&pool, "apocenter").await;
    let alternate = wordlists_support::next::published_entry_with_alias(
        &pool,
        "centre",
        &["中心"],
        Some("center"),
    )
    .await;
    let exact = entry(&pool, "center").await;

    for (page, expected) in [vec![exact], vec![alternate], vec![partial], vec![]]
        .into_iter()
        .enumerate()
    {
        let page = page + 1;
        let (status, body) = call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary?q=CENTER&page_size=1&page={page}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["pagination"]["total"], 3);
        let ids: Vec<_> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| &item["content"]["entry_id"])
            .collect();
        assert_eq!(json!(ids), json!(expected), "page {page}");
    }
}

#[sqlx::test]
async fn dictionary_matches_partial_spellings_and_returns_empty_when_missing(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let advantage = entry(&pool, "advantage").await;
    let agency = entry(&pool, "agency").await;

    for (query, expected) in [
        ("%20AGEN%20", vec![agency]),
        ("vant", vec![advantage]),
        ("zzzxzz", vec![]),
    ] {
        let (status, body) = call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary?q={query}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["pagination"]["total"], expected.len());
        let ids: Vec<_> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| &item["content"]["entry_id"])
            .collect();
        assert_eq!(json!(ids), json!(expected), "q={query}");
    }
}

#[sqlx::test]
async fn dictionary_matches_published_surface_but_not_draft_or_old_publication(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let id = wordlists_support::next::published_entry_with_alias(
        &pool,
        "centre",
        &["中心"],
        Some("center"),
    )
    .await;
    let read = |q: &str| format!("/api/v1/dictionary?q={q}");
    let (status, found) = call(&state, &auth, "GET", &read("center"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["items"][0]["content"]["entry_id"], json!(id));
    wordlists_support::next::republish(&pool, id, |draft| {
        for side in ["uk", "us"] {
            draft["form_editor"]["contents"][1]["regional_variants"][side]["spelling"] =
                json!("middle");
        }
    })
    .await;
    assert_eq!(
        call(&state, &auth, "GET", &read("center"), Value::Null)
            .await
            .1["pagination"]["total"],
        0
    );
    assert_eq!(
        call(&state, &auth, "GET", &read("middle"), Value::Null)
            .await
            .1["items"][0]["content"]["entry_id"],
        json!(id)
    );
}

#[sqlx::test]
async fn dictionary_audio_signs_only_current_published_references(pool: PgPool) {
    use tsz_rust::platform::storage::{
        MemoryAdapter, StoragePolicy, StoragePrivacy, StorageRegistry, StorageSpace,
    };
    let (mut state, auth) = setup_bound(&pool).await;
    let store = MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(
            StoragePrivacy::Private,
            1024,
            std::time::Duration::from_secs(60),
            None,
        )
        .unwrap(),
    );
    state.object_storage = StorageRegistry::from_stores([store]).unwrap();
    let id = full_entry(&pool, "sound").await;
    let manager = admin(&pool).await;
    let asset = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$3,'audio/mpeg',10,'en-GB','female','sound.mp3',$4)").bind(asset).bind(format!("assets/{asset}.mp3")).bind(format!("uploads/{asset}.mp3")).bind(manager).execute(&pool).await.unwrap();
    let mut snapshot = current_snapshot(&pool, id).await;
    formal_audio_fixture(&pool, id, asset, "sonia", "en-GB", true).await;
    let unselected = Uuid::now_v7();
    snapshot["draft"]["form_editor"]["contents"][0]["regional_variants"]["uk"]["pronunciations"]
        [0]["voice_profile"] = json!({"voices":[
        {"voice_id":"sonia","enabled":false,"rate_percent":-25,"version_id":Uuid::now_v7(),"version_name":"备选","locale":"en-GB","audio_asset_id":unselected},
        {"voice_id":"sonia","enabled":true,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"正式","locale":"en-GB","audio_asset_id":asset}
    ]});
    append_frozen(&pool, id, &snapshot).await;
    let path = format!("/api/v1/dictionary/entries/{id}/audio/{asset}");
    let signed = call(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(signed.0, StatusCode::OK, "{}", signed.1);
    assert_eq!(signed.1["url_expires_in_seconds"], 60);
    assert_eq!(
        call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary/entries/{id}/audio/{unselected}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let other = full_entry(&pool, "unrelated").await;
    assert_eq!(
        call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary/entries/{other}/audio/{asset}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE lexicon_next.entries SET status='archived' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&state, &auth, "GET", &path, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn dictionary_v3_keeps_native_regions_and_supplements_without_legacy_fallback(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let id = full_entry(&pool, "regions").await;
    let mut snapshot = current_snapshot(&pool, id).await;
    let version = |locale: &str, enabled| json!({"voice_id":locale.to_ascii_lowercase(),"enabled":enabled,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"自然","locale":locale,"audio_asset_id":Uuid::now_v7()});
    snapshot["draft"]["form_editor"]["contents"][0]["regional_variants"]["uk"]["pronunciations"]
        [0]["voice_profile"] = json!({"voices":[version("en-AU",true),version("en-CA",true),version("en-IN",true),version("en-IE",true),version("en-GB",false)]});
    for setting in
        snapshot["draft"]["form_editor"]["contents"][0]["regional_variants"]["uk"]["pronunciations"]
            [0]["voice_profile"]["voices"]
            .as_array()
            .unwrap()
    {
        formal_audio_fixture(
            &pool,
            id,
            Uuid::parse_str(setting["audio_asset_id"].as_str().unwrap()).unwrap(),
            setting["voice_id"].as_str().unwrap(),
            setting["locale"].as_str().unwrap(),
            true,
        )
        .await;
    }
    append_frozen(&pool, id, &snapshot).await;
    let path = format!("/api/v1/dictionary/entries/{id}");
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", auth.security_version)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .uri(&path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("X-TSZ-Voice-Versions", "v2")
                .header("X-TSZ-Voice-Locales", "v1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let items = body["audio"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    for (locale, group) in [
        ("en-AU", "uk"),
        ("en-CA", "us"),
        ("en-IN", "other"),
        ("en-IE", "other"),
    ] {
        assert!(
            items
                .iter()
                .any(|item| item["locale"] == locale && item["accent_group"] == group)
        );
    }
    // A model whose current capability is unavailable is filtered individually.
    sqlx::query(
        "UPDATE speech.voices SET provider_voice_id='en-AU-UnverifiedNeural' WHERE alias='en-au'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .uri(&path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("X-TSZ-Voice-Versions", "v2")
                .header("X-TSZ-Voice-Locales", "v1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let filtered: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(filtered["audio"].as_array().unwrap().len(), 3);
    let old = call(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(old.0, StatusCode::OK);
    assert_eq!(old.1["audio"], json!([]));
    let mut flash = version("en-US", true);
    flash["voice_id"] = json!("azure-hd-flash-test");
    formal_audio_fixture(
        &pool,
        id,
        Uuid::parse_str(flash["audio_asset_id"].as_str().unwrap()).unwrap(),
        "azure-hd-flash-test",
        "en-US",
        true,
    )
    .await;
    let mut snapshot = current_snapshot(&pool, id).await;
    snapshot["draft"]["form_editor"]["contents"][0]["regional_variants"]["uk"]["pronunciations"]
        [0]["voice_profile"]["voices"] = json!([flash]);
    append_frozen(&pool, id, &snapshot).await;
    assert_eq!(
        call(&state, &auth, "GET", &path, Value::Null).await.1["audio"],
        json!([])
    );
    let response = tsz_rust::router(state)
        .oneshot(
            Request::builder()
                .uri(&path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("X-TSZ-Voice-Versions", "v2")
                .header("X-TSZ-Voice-Locales", "v1")
                .header("X-TSZ-Voice-Models", "v1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let response: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(response["audio"].as_array().unwrap().len(), 1);
    assert!(response["audio"][0].get("hd_flash").is_none());
}

#[sqlx::test]
async fn dictionary_only_exposes_examples_frozen_with_the_current_word(pool: PgPool) {
    use tsz_rust::platform::storage::{
        MemoryAdapter, StoragePolicy, StoragePrivacy, StorageRegistry, StorageSpace,
    };
    let (mut state, auth) = setup_bound(&pool).await;
    let store = MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(
            StoragePrivacy::Private,
            1024,
            std::time::Duration::from_secs(60),
            None,
        )
        .unwrap(),
    );
    state.object_storage = StorageRegistry::from_stores([store]).unwrap();
    let id = full_entry(&pool, "apple").await;
    let actor = admin(&pool).await;
    let asset = Uuid::now_v7();
    formal_audio_fixture(&pool, id, asset, "recorded", "en-GB", false).await;
    let mut raw = current_snapshot(&pool, id).await;
    let sentence = Uuid::now_v7();
    let rich = |text: &str| json!({"version":2,"text":text,"annotations":[]});
    raw["draft"]["senses"][0]["sentence_ids"] = json!([sentence]);
    raw["sentence_resources"] = json!([{"id":sentence,"owner_id":actor,"target_language":"en","revision":1,"updated_at":"2026-11-01T00:00:00Z","reference_count":1,"draft":{"schema_version":1,"variants":[{"id":Uuid::now_v7(),"locale":"en","level":"A1","content":rich("An apple."),"translations":[{"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency","content":rich("一个苹果。")}],"audio_assets":[{"id":asset,"locale":"en-GB","gender":"female","content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,"original_name":"fixture.mp3","created_at":"2026-11-01T00:00:00Z"}]}]}}]);
    append_frozen(&pool, id, &raw).await;
    let path = format!("/api/v1/dictionary/entries/{id}");
    let audio_path = format!("{path}/audio/{asset}");
    let (_, shown) = call(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(
        shown["examples"][0]["translation"]["text"], "一个苹果。",
        "{shown}"
    );
    assert!(!shown.to_string().contains("owner_id"));
    assert_eq!(
        call(&state, &auth, "GET", &audio_path, Value::Null).await.0,
        StatusCode::OK
    );
    raw["draft"]["senses"][0]["sentence_ids"] = json!([]);
    raw["sentence_resources"] = json!([]);
    append_frozen(&pool, id, &raw).await;
    assert_eq!(
        call(&state, &auth, "GET", &path, Value::Null).await.1["examples"],
        json!([])
    );
    assert_eq!(
        call(&state, &auth, "GET", &audio_path, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn dictionary_audio_keeps_source_text_dialect_separate_from_voice_locale(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let id = full_entry(&pool, "sourceaudio").await;
    let mut snapshot = current_snapshot(&pool, id).await;
    let grammar_id = Uuid::now_v7();
    snapshot["draft"]["grammar_structures"] =
        json!([{"id":grammar_id,"part_of_speech":"noun","variants":[]}]);
    let grammar = &mut snapshot["draft"]["grammar_structures"][0];
    let mut uk = json!({"id":Uuid::now_v7(),"locale":"en-GB","content":{"version":2,"text":"colour","annotations":[]}});
    let mut us = uk.clone();
    let uk_asset = Uuid::now_v7();
    let us_asset = Uuid::now_v7();
    uk["locale"] = json!("en-GB");
    uk["content"]["text"] = json!("colour");
    us["id"] = json!(Uuid::now_v7());
    us["locale"] = json!("en-US");
    us["content"]["text"] = json!("color");
    for (variant, asset) in [(&mut uk, uk_asset), (&mut us, us_asset)] {
        variant["voice_profile"] = json!({"voices":[{"voice_id":"neerja","enabled":true,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"印度补充","locale":"en-IN","audio_asset_id":asset}]});
    }
    formal_audio_fixture(&pool, id, uk_asset, "neerja", "en-IN", true).await;
    formal_audio_fixture(&pool, id, us_asset, "neerja", "en-IN", true).await;
    grammar["variants"] = json!([uk, us]);
    append_frozen(&pool, id, &snapshot).await;
    let path = format!("/api/v1/dictionary/entries/{id}");
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", auth.security_version)
        .unwrap();
    for models in [false, true] {
        let mut request = Request::builder()
            .uri(&path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("X-TSZ-Voice-Versions", "v2")
            .header("X-TSZ-Voice-Locales", "v1");
        if models {
            request = request.header("X-TSZ-Voice-Models", "v1");
        }
        let response = tsz_rust::router(state.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let items = body["audio"].as_array().unwrap();
        let uk = items
            .iter()
            .find(|item| item["asset_id"] == uk_asset.to_string())
            .unwrap();
        let us = items
            .iter()
            .find(|item| item["asset_id"] == us_asset.to_string())
            .unwrap();
        assert_eq!(uk["locale"], "en-IN");
        assert_eq!(us["locale"], "en-IN");
        if models {
            assert_eq!(uk["source_dialect"], "uk");
            assert_eq!(us["source_dialect"], "us");
        } else {
            assert!(uk.get("source_dialect").is_none());
            assert!(us.get("source_dialect").is_none());
        }
    }
}

#[sqlx::test]
async fn dictionary_prefers_active_speech_and_spelling_recordings_before_legacy_versions(
    pool: PgPool,
) {
    let (state, auth) = setup_bound(&pool).await;
    let id = full_entry(&pool, "activesource").await;
    let original = current_snapshot(&pool, id).await;
    let legacy = Uuid::now_v7();
    let inactive = Uuid::now_v7();
    let profile = |asset| json!({"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"saved","locale":"en-GB","audio_asset_id":asset}]});
    formal_audio_fixture(&pool, id, legacy, "sonia", "en-GB", true).await;
    for spelling in [false, true] {
        let active = Uuid::now_v7();
        formal_audio_fixture(&pool, id, active, "sonia", "en-GB", !spelling).await;
        let mut snapshot = original.clone();
        let target = snapshot["draft"]["form_editor"]["pos"][0]["forms"][0]["regional_bindings"]["uk"]["pronunciations"][0]["id"].clone();
        let variant =
            &mut snapshot["draft"]["form_editor"]["contents"][0]["regional_variants"]["uk"];
        let text = variant["spelling"].clone();
        let pronunciation = &mut variant["pronunciations"][0];
        pronunciation["voice_profile"] = profile(legacy);
        pronunciation["synthesis"] = json!({"alphabet":"ipa","ipa":"test","ups":"","use_spelling":spelling,
            "uk":{"ipa":"test","ups":"","ipa_speech":{"content":{"version":2,"text":text,"annotations":[]},"voice_profile":profile(active)},
            "ups_speech":{"content":{"version":2,"text":text,"annotations":[]},"voice_profile":profile(inactive)}}});
        if spelling {
            variant["spelling_speech"] = json!({"content":{"version":2,"text":text,"annotations":[]},"voice_profile":{"voices":[]},
                "audio_assets":[{"id":active,"locale":"en-GB","gender":"female","content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,"original_name":"fixture.mp3","created_at":"2026-10-29T00:00:00Z"}]});
        }
        append_frozen(&pool, id, &snapshot).await;
        let (status, body) = call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary/entries/{id}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let audio = body["audio"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["target_id"] == target)
            .collect::<Vec<_>>();
        assert_eq!(audio[0]["asset_id"], json!(active), "{body}");
        assert!(audio.iter().any(|item| item["asset_id"] == json!(legacy)));
        assert!(audio.iter().all(|item| item["asset_id"] != json!(inactive)));
    }
}

#[sqlx::test]
async fn dictionary_batch_keeps_generated_audio_order_and_rechecks_disabled_voices(pool: PgPool) {
    dictionary_batch_audio(&pool, true).await;
}

#[sqlx::test]
async fn dictionary_batch_keeps_recordings_without_catalog_voices(pool: PgPool) {
    dictionary_batch_audio(&pool, false).await;
}

async fn dictionary_batch_audio(pool: &PgPool, generated: bool) {
    let (state, auth) = setup_bound(pool).await;
    let mut expected = Vec::new();
    for label in ["catalogbatcha", "catalogbatchb"] {
        let id = full_entry(pool, label).await;
        let assets = [Uuid::now_v7(), Uuid::now_v7()];
        for asset in assets {
            formal_audio_fixture(pool, id, asset, "sonia", "en-GB", generated).await;
        }
        let mut snapshot = current_snapshot(pool, id).await;
        let target=snapshot["draft"]["form_editor"]["pos"][0]["forms"][0]["regional_bindings"]["uk"]["pronunciations"][0]["id"].clone();
        let variant =
            &mut snapshot["draft"]["form_editor"]["contents"][0]["regional_variants"]["uk"];
        let pronunciation = &mut variant["pronunciations"][0];
        if generated {
            let failed = Uuid::now_v7();
            formal_audio_fixture(pool, id, failed, "sonia", "en-GB", true).await;
            sqlx::query("UPDATE lexicon.audio_generations SET state='failed' WHERE asset_id=$1")
                .bind(failed)
                .execute(pool)
                .await
                .unwrap();
            pronunciation["voice_profile"] = json!({"voices":([assets[1],failed,assets[0]].map(|asset|
                json!({"voice_id":"sonia","enabled":true,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"saved","locale":"en-GB","audio_asset_id":asset})))});
        } else {
            pronunciation["audio_assets"] = json!(([assets[1],assets[0]].map(|asset|
                json!({"id":asset,"locale":"en-GB","gender":"female","content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,"original_name":"fixture.mp3","created_at":"2026-11-01T00:00:00Z"}))));
        }
        append_frozen(pool, id, &snapshot).await;

        expected.push((id, target, vec![assets[1], assets[0]]));
    }
    let path = "/api/v1/dictionary?q=catalogbatch";
    let (status, body) = call(&state, &auth, "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), expected.len());
    for (item, (id, target, assets)) in items.iter().zip(expected) {
        assert_eq!(item["content"]["entry_id"], json!(id));
        assert_eq!(
            item["audio"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|audio| audio["target_id"] == target)
                .map(|audio| audio["asset_id"].clone())
                .collect::<Vec<_>>(),
            assets.into_iter().map(|id| json!(id)).collect::<Vec<_>>()
        );
    }
    if generated {
        sqlx::query("UPDATE speech.voices SET enabled=false WHERE alias='sonia'")
            .execute(pool)
            .await
            .unwrap();
        let (status, body) = call(&state, &auth, "GET", path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["audio"] == json!([]))
        );
    }
}

// Explicit formal-asset prerequisites for publication fixtures. Read APIs never repair data.
async fn formal_audio_fixture(
    pool: &PgPool,
    entry: Uuid,
    asset: Uuid,
    alias: &str,
    locale: &str,
    generated: bool,
) {
    let actor: Uuid = sqlx::query_scalar("SELECT owner_id FROM lexicon_next.entries WHERE id=$1")
        .bind(entry)
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,$3,'female','fixture.mp3',$4) ON CONFLICT(id) DO NOTHING")
        .bind(asset).bind(format!("fixtures/{asset}.mp3")).bind(locale).bind(actor).execute(pool).await.unwrap();
    if generated {
        let provider = if alias.starts_with("azure-hd-flash-") {
            "en-US-Tiana:DragonHDFlashLatestNeural"
        } else {
            match locale {
                "en-GB" => "en-GB-SoniaNeural",
                "en-AU" => "en-AU-NatashaNeural",
                "en-CA" => "en-CA-ClaraNeural",
                "en-IE" => "en-IE-EmilyNeural",
                _ => "en-IN-NeerjaNeural",
            }
        };
        let accent = match locale {
            "en-GB" | "en-AU" => "gb",
            "en-US" | "en-CA" => "us",
            _ => "none",
        };
        sqlx::query("INSERT INTO speech.voices(id,alias,provider,provider_voice_id,locale,accent,gender,styles,provider_version) VALUES($1,$2,'azure',$3,$4,$5,'female','[]','v1') ON CONFLICT(alias) DO UPDATE SET enabled=true")
            .bind(Uuid::now_v7()).bind(alias).bind(provider).bind(locale).bind(accent).execute(pool).await.unwrap();
        let content = json!({"version":2,"text":"fixture","annotations":[]});
        sqlx::query("INSERT INTO lexicon.audio_generations(asset_id,request_id,created_by_admin_id,input_hash,source,voice,resolved_content,state) VALUES($1,$2,$3,$4,$5,'{}',$6,'ready')")
            .bind(asset).bind(Uuid::now_v7()).bind(actor).bind(vec![0u8;32]).bind(json!({"kind":"text","content":content,"form_links":[]})).bind(content).execute(pool).await.unwrap();
    }
}

async fn current_snapshot(pool: &PgPool, id: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT snapshot FROM lexicon_next.dictionary_publications WHERE entry_id=$1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

// Reader fixtures include historical voice settings. Append an immutable version and
// register only the assets present in its owned word or sentence document.
async fn append_frozen(pool: &PgPool, id: Uuid, raw: &Value) {
    let mut tx = pool.begin().await.unwrap();
    let (revision,lifecycle,actor):(i64,i64,Uuid)=sqlx::query_as("UPDATE lexicon_next.entries SET revision=revision+1,lifecycle_revision=lifecycle_revision+1 WHERE id=$1 RETURNING revision,lifecycle_revision,owner_id").bind(id).fetch_one(&mut *tx).await.unwrap();
    let pub_id = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon_next.draft_revisions(entry_id,revision,actor_id,document) VALUES($1,$2,$3,$4)").bind(id).bind(revision).bind(actor).bind(&raw["draft"]).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon_next.publications(id,entry_id,revision,lifecycle_revision,published_by_admin_id,snapshot) VALUES($1,$2,$3,$4,$5,$6)").bind(pub_id).bind(id).bind(revision).bind(lifecycle).bind(actor).bind(raw).execute(&mut *tx).await.unwrap();
    sqlx::query("WITH docs AS (SELECT $2::uuid AS resource_id,$3::jsonb->'draft' AS doc UNION ALL SELECT (s->>'id')::uuid,s->'draft' FROM jsonb_array_elements($3->'sentence_resources') s)
        INSERT INTO lexicon_next.publication_audio_references(publication_id,asset_id,resource_id)
        SELECT DISTINCT $1,a.id,d.resource_id FROM docs d CROSS JOIN LATERAL (SELECT v FROM jsonb_path_query(d.doc,'$.**.audio_asset_id') v UNION SELECT v FROM jsonb_path_query(d.doc,'$.**.audio_assets[*].id') v) assets JOIN lexicon.audio_assets a ON a.id::text=assets.v#>>'{}'").bind(pub_id).bind(id).bind(raw).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

#[sqlx::test]
async fn feedback_resolution_uses_lookup_alias_without_learning_surfaces(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let actor = admin(&pool).await;
    let path = "/api/v1/admin/lexicon-next/lookup-issues";
    let (status, _) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/feedback",
        json!({"category":"missing_word","term":"colour","idempotency_key":Uuid::new_v4()}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (_, page) = admin_call(&state, actor, "GET", path, Value::Null).await;
    let target = format!("{path}/{}", page["items"][0]["id"].as_str().unwrap());
    let entry = wordlists_support::next::published_entry_with_alias(
        &pool,
        "color",
        &["颜色"],
        Some("colour"),
    )
    .await;
    let publication: Uuid = sqlx::query_scalar(
        "SELECT publication_id FROM lexicon_next.dictionary_publications WHERE entry_id=$1",
    )
    .bind(entry)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM learning_source.next_surfaces WHERE publication_id=$1")
        .bind(publication)
        .execute(&pool)
        .await
        .unwrap();
    let (status,result)=admin_call(&state,actor,"PATCH",&target,json!({"expected_revision":1,"status":"resolved","reason":"确认地区拼写","publication_id":publication})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
}

#[sqlx::test]
async fn feedback_requires_a_visible_target_for_content_reports(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let entry = full_entry(&pool, "book").await;
    let publication: Uuid = sqlx::query_scalar(
        "SELECT publication_id FROM lexicon_next.dictionary_publications WHERE entry_id=$1",
    )
    .bind(entry)
    .fetch_one(&pool)
    .await
    .unwrap();
    for category in ["audio", "example", "definition", "missing_sense"] {
        let (status,body)=call(&state,&auth,"POST","/api/v1/dictionary/feedback",json!({"category":category,"entry_id":entry,"publication_id":publication,"idempotency_key":Uuid::new_v4()})).await;
        assert_eq!(
            status,
            if category == "missing_sense" {
                StatusCode::ACCEPTED
            } else {
                StatusCode::BAD_REQUEST
            },
            "{category}: {body}"
        );
    }
}
#[sqlx::test]
async fn feedback_cleans_punctuation_without_losing_abbreviations(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    for term in ["“notebook”", "notebook,", "U.S.A."] {
        let (status, body) = call(
            &state,
            &auth,
            "POST",
            "/api/v1/dictionary/feedback",
            json!({"category":"missing_word","term":term,"idempotency_key":Uuid::new_v4()}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{term}: {body}");
    }
    let terms: Vec<String> = sqlx::query_scalar(
        "SELECT term FROM lexicon_next.lookup_issues ORDER BY term COLLATE \"C\"",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(terms, ["U.S.A.", "notebook"]);
}

#[sqlx::test]
async fn prefix_suggestions_explain_an_inflected_or_regional_spelling(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    wordlists_support::next::published_entry_with_alias(&pool, "color", &["颜色"], Some("colour"))
        .await;
    let (status, result) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"colou"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        result["suggestions"][0]["candidate"]["matches"][0]["surface"],
        "colour"
    );
    assert_eq!(result["exact_groups"], json!([]));
}

#[sqlx::test]
async fn lookup_supports_typographic_hyphens_and_feedback(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let entry_id = entry(&pool, "well-known").await;
    let (status, result) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"well‑known"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        result["exact_groups"][0]["entry_id"],
        entry_id.to_string(),
        "{result}"
    );
    let (status, result) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/feedback",
        json!({"category":"missing_word","term":"well‑read","idempotency_key":Uuid::new_v4()}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{result}");
}

#[sqlx::test]
async fn lookup_keeps_sentence_style_and_equivalent_only_senses(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let entry_id = wordlists_support::next::published_entry(&pool, "bank", &["银行", "河岸"]).await;
    wordlists_support::next::republish(&pool, entry_id, |draft| {
        let senses = draft["senses"].as_array_mut().unwrap();
        let explanation = senses[0]["definitions"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|d| d["locale"] == "zh-Hans")
            .unwrap();
        explanation["style"] = json!("sentence");
        explanation["text"] = json!("人们在这里存钱。");
        senses[1]["definitions"]
            .as_array_mut()
            .unwrap()
            .retain(|d| d["locale"] != "zh-Hans");
    })
    .await;
    let (status, result) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"bank"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let senses = result["exact_groups"][0]["senses"].as_array().unwrap();
    assert_eq!(senses.len(), 2, "{result}");
    assert_eq!(senses[0]["gloss"], "人们在这里存钱。");
    assert_eq!(senses[1]["gloss"], "河岸");
}

#[sqlx::test]
async fn suggest_preserves_exact_prefix_and_corrects_only_published_words(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let exact = entry(&pool, "app").await;
    let longer = full_entry(&pool, "apple").await;
    let receive = entry(&pool, "receive").await;
    let (status, body) = call(
        &state,
        &auth,
        "GET",
        "/api/v1/dictionary/suggest?q=app",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["entry_id"], exact.to_string());
    assert_eq!(body["items"][1]["entry_id"], longer.to_string());
    assert_eq!(body["items"][1]["term"], "apple");
    assert!(
        body["items"][1]["gloss"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    for q in ["recieve", "receve", "receivve", "receiva"] {
        let (_, body) = call(
            &state,
            &auth,
            "GET",
            &format!("/api/v1/dictionary/suggest?q={q}"),
            Value::Null,
        )
        .await;
        assert_eq!(
            body["items"][0]["entry_id"],
            receive.to_string(),
            "{q}: {body}"
        );
        assert_eq!(body["items"][0]["correction"], true);
    }
    let (_, body) = call(
        &state,
        &auth,
        "POST",
        "/api/v1/dictionary/lookup",
        json!({"q":"recieve"}),
    )
    .await;
    assert_eq!(body["suggestions"][0]["candidate"]["headword"], "receive");
}

#[sqlx::test]
async fn suggest_rechecks_visibility_and_declines_ambiguous_corrections(pool: PgPool) {
    let (state, auth) = setup_bound(&pool).await;
    let a = entry(&pool, "boat").await;
    let b = entry(&pool, "boot").await;
    let suggest =
        |term: &'static str| async { call(&state, &auth, "GET", term, Value::Null).await };
    assert_eq!(
        suggest("/api/v1/dictionary/suggest?q=b").await.0,
        StatusCode::BAD_REQUEST
    );
    let typo = "/api/v1/dictionary/suggest?q=boet";
    assert_eq!(suggest(typo).await.1["items"], json!([]));
    wordlists_support::next::set_archived(&pool, b, true).await;
    assert_eq!(suggest(typo).await.1["items"][0]["entry_id"], a.to_string());
    wordlists_support::next::set_archived(&pool, a, true).await;
    for path in [
        typo,
        "/api/v1/dictionary/suggest?q=bo",
        "/api/v1/dictionary/suggest?q=boat",
    ] {
        let (status, body) = suggest(path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"], json!([]));
    }
}
