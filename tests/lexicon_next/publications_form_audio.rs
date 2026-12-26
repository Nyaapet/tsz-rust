use super::*;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tsz_rust::{
    platform::storage::{
        MemoryAdapter, StoragePolicy, StoragePrivacy, StorageRegistry, StorageSpace,
    },
    speech::{SpeechError, SpeechErrorKind, SpeechProvider, SynthesisRequest, SynthesizedAudio},
};

#[derive(Default)]
struct LocalSpeech {
    calls: AtomicUsize,
    fail_after_first: AtomicBool,
    hold_first: AtomicBool,
    started: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl SpeechProvider for LocalSpeech {
    fn provider_name(&self) -> &'static str {
        "azure"
    }

    async fn synthesize(&self, _: &SynthesisRequest) -> Result<SynthesizedAudio, SpeechError> {
        let previous_calls = self.calls.fetch_add(1, Ordering::SeqCst);
        if previous_calls == 0 && self.hold_first.load(Ordering::SeqCst) {
            self.started.notify_one();
            tokio::time::timeout(Duration::from_secs(12), self.resume.notified())
                .await
                .expect("test should release the provider");
        }
        if previous_calls > 0 && self.fail_after_first.load(Ordering::SeqCst) {
            return Err(SpeechError::new(SpeechErrorKind::Unavailable, None));
        }
        Ok(SynthesizedAudio {
            bytes: b"ID3-local-publication-test".to_vec(),
            content_type: "audio/mpeg",
            provider_request_id: None,
        })
    }
}

async fn configured_draft(
    pool: &PgPool,
    can_generate: bool,
) -> (AppState, Arc<LocalSpeech>, Uuid, String, Value) {
    let mut permissions = PUBLISH.to_vec();
    if can_generate {
        permissions.push("speech.generate");
    }
    let actor = admin(pool, &permissions).await;
    let speech = Arc::new(LocalSpeech::default());
    let mut state = AppState::for_test(pool.clone());
    state.speech_provider = Some(speech.clone());
    state.object_storage = StorageRegistry::from_stores([MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(StoragePrivacy::Private, 1024, Duration::from_secs(60), None).unwrap(),
    )])
    .unwrap();
    tsz_rust::speech::preview::PreviewRepository::new(pool.clone())
        .ensure_catalog_voices()
        .await
        .unwrap();
    let (path, entry) = fixture(&state, pool, actor).await;
    let mut draft = entry["draft"].clone();
    let content = &mut draft["form_editor"]["contents"][0];
    content["dialect_rules"]["spelling_mode"] = json!("unified");
    for (side, locale, alias) in [
        ("uk", "en-GB", "en-gb-sonianeural"),
        ("us", "en-US", "en-us-davisneural"),
    ] {
        let region = &mut content["regional_variants"][side];
        region["spelling"] = json!("centre");
        let profile = json!({
            "content":{"version":2,"text":"centre","annotations":[]},
            "voice_profile":{"dubbing":{"area":"word","uk":{"mode":"local"},"us":{"mode":"local"}},"voices":[{"version_id":Uuid::now_v7(),"version_name":side,"voice_id":alias,"locale":locale,"rate_percent":0,"enabled":true}]}
        });
        // Cover the historical spelling owner and the newer per-reading owner in the same form.
        if side == "uk" {
            region["spelling_speech"] = profile;
        } else {
            region["pronunciations"][0]["synthesis"] = json!({
                "alphabet":"ipa","ipa":"","ups":"","us":{"source":"spelling","ipa":"","ups":"","spelling_speech":profile}
            });
        }
    }
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":entry["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["draft"], saved["draft"]);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 0);
    assert!(ready_assets(pool, actor).await.is_empty());
    (state, speech, actor, path, saved)
}

async fn ready_assets(pool: &PgPool, actor: Uuid) -> Vec<(String, Uuid)> {
    sqlx::query_as("SELECT a.locale, a.id FROM lexicon.audio_generations g JOIN lexicon.audio_assets a ON a.id=g.asset_id WHERE g.created_by_admin_id=$1 AND g.state='ready' ORDER BY a.locale,a.id")
        .bind(actor)
        .fetch_all(pool)
        .await.unwrap()
}

fn has_issue(check: &Value, field: &str) -> bool {
    check["issues"]
        .as_array()
        .is_some_and(|issues| issues.iter().any(|issue| issue["field"] == field))
}

async fn change_uk_rate(
    state: &AppState,
    actor: Uuid,
    path: &str,
    saved: &Value,
    rate: i16,
) -> Value {
    let mut draft = saved["draft"].clone();
    draft["form_editor"]["contents"][0]["regional_variants"]["uk"]["spelling_speech"]["voice_profile"]
        ["voices"][0]["rate_percent"] = json!(rate);
    let (status, changed) = full_call(
        state,
        actor,
        "PUT",
        path,
        json!({"expected_revision":saved["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    changed
}

async fn poll(state: &AppState, actor: Uuid, path: &str, saved: &Value) -> Value {
    let (status, result) = full_call(
        state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        json!({"base_revision":saved["revision"],"base_lifecycle_revision":1,"poll_only":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    result
}

async fn completed_check(
    state: &AppState,
    actor: Uuid,
    path: &str,
    saved: &Value,
) -> (StatusCode, Value) {
    let url = format!("{path}/publication-preview");
    let mut input = json!({"base_revision":saved["revision"],"base_lifecycle_revision":1});
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let (status, check) = full_call(state, actor, "POST", &url, input.clone()).await;
            if !has_issue(&check, "form_audio_preparing") {
                return (status, check);
            }
            input["poll_only"] = json!(true);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("local provider should complete publication preparation")
}

async fn read_demo_readiness(state: &AppState, actor: Uuid, path: &str, saved: &Value) -> Value {
    let response = tsz_rust::router(state.clone())
        .oneshot(Request::builder()
            .method("POST")
            .uri(format!("{ROOT}{path}/publication-preview"))
            .header("Authorization", format!("Bearer {}", state.admin_token_manager.generate(actor, "admin").unwrap()))
            .header("Content-Type", "application/json")
            .header("X-TSZ-Follow-Along-Readiness", "v1")
            .body(Body::from(json!({
                "base_revision": saved["revision"], "base_lifecycle_revision": 1, "poll_only": true
            }).to_string())).unwrap())
        .await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[sqlx::test]
async fn prepared_audio_is_scoped_to_the_checked_revision_and_explicit_clients(pool: PgPool) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    let url = format!("{path}/publication-preview");
    let read = |revision| {
        let state = state.clone();
        let url = url.clone();
        async move {
            request(
                &state,
                actor,
                "POST",
                &url,
                &json!({"base_revision":revision,"base_lifecycle_revision":1,"poll_only":true}),
                &[("x-tsz-next-form-audio-preview", "v1")],
            )
            .await
        }
    };
    let (code, pending) = read(saved["revision"].clone()).await;
    assert_eq!(code, StatusCode::OK, "{pending}");
    assert!(pending.get("prepared_form_audio").is_none());
    let (code, legacy) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(code, StatusCode::OK);
    assert!(legacy.get("prepared_form_audio").is_none());
    let (code, checked) = read(saved["revision"].clone()).await;
    assert_eq!(code, StatusCode::OK, "{checked}");
    let clips = checked["prepared_form_audio"]
        .as_array()
        .expect("missing prepared clips");
    assert_eq!(clips.len(), 2);
    for (locale, asset) in ready_assets(&pool, actor).await {
        let side = if locale == "en-GB" { "uk" } else { "us" };
        let binding =
            &saved["draft"]["form_editor"]["pos"][0]["forms"][0]["regional_bindings"][side];
        let clip = clips.iter().find(|clip| clip["locale"] == locale).unwrap();
        assert_eq!(clip["asset_id"], json!(asset));
        assert!(
            clip["target_id"] == binding["id"]
                || clip["target_id"] == binding["pronunciations"][0]["id"]
        );
    }
    assert_eq!(legacy["preview_token"], checked["preview_token"]);
    let changed = change_uk_rate(&state, actor, &path, &saved, -12).await;
    let (code, latest) = read(changed["revision"].clone()).await;
    assert_eq!(code, StatusCode::OK, "{latest}");
    assert!(latest.get("prepared_form_audio").is_none());
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test]
async fn publication_readiness_distinguishes_preview_configuration_from_frozen_demo(pool: PgPool) {
    let (state, _, actor, path, saved) = configured_draft(&pool, true).await;
    let pending = read_demo_readiness(&state, actor, &path, &saved).await;
    assert_eq!(
        pending["follow_along_readiness"][0]["state"],
        "not_prepared"
    );
    let (status, legacy) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert!(legacy.get("follow_along_readiness").is_none(), "{legacy}");
    let checked = read_demo_readiness(&state, actor, &path, &saved).await;
    let rows = checked["follow_along_readiness"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["state"] == "ready"), "{rows:?}");
}

#[sqlx::test]
async fn american_plural_audio_does_not_mark_an_american_base_ready(pool: PgPool) {
    let (state, _, actor, path, initial) = configured_draft(&pool, true).await;
    let mut draft = initial["draft"].clone();
    let editor = &mut draft["form_editor"];
    let mut plural = wordlists_support::next::form_editor("centres", "centers");
    plural["pos"][0]["forms"][0]["form_type"] = json!("plural");
    let mut synthesis =
        editor["contents"][0]["regional_variants"]["us"]["pronunciations"][0]["synthesis"].take();
    let saved_source = synthesis.clone();
    synthesis["us"]["spelling_speech"]["content"]["text"] = json!("centers");
    let base_variant = &mut editor["contents"][0]["regional_variants"]["us"]["pronunciations"][0];
    base_variant.as_object_mut().unwrap().remove("synthesis");
    plural["contents"][0]["regional_variants"]["us"]["pronunciations"][0]["synthesis"] = synthesis;
    editor["contents"]
        .as_array_mut()
        .unwrap()
        .push(plural["contents"][0].take());
    editor["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .push(plural["pos"][0]["forms"][0].take());
    editor["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .push(plural["pos"][0]["form_groups"][0]["members"][0].take());

    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({
            "expected_revision":initial["revision"],"draft":draft
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, checked) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(checked["can_publish"], true, "{checked}");
    assert!(
        ready_assets(&pool, actor)
            .await
            .iter()
            .any(|(locale, _)| locale == "en-US")
    );
    let readiness = read_demo_readiness(&state, actor, &path, &saved).await;
    assert_eq!(
        readiness["follow_along_readiness"][0]["state"], "ready",
        "{readiness}"
    );
    let us = &readiness["follow_along_readiness"][1];
    assert_eq!(us["state"], "missing_source", "{us}");
    assert_eq!(
        us["form_id"],
        saved["draft"]["form_editor"]["pos"][0]["forms"][0]["id"]
    );

    let mut draft = saved["draft"].clone();
    draft["form_editor"]["contents"][0]["regional_variants"]["us"]["pronunciations"][0]["synthesis"] =
        saved_source;
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({
            "expected_revision": saved["revision"],"draft":draft
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, checked) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(checked["can_publish"], true, "{checked}");
    let now = read_demo_readiness(&state, actor, &path, &saved).await;
    assert_eq!(now["follow_along_readiness"][1]["state"], "ready", "{now}");
}

#[sqlx::test]
async fn preview_prepares_regional_assets_once_and_confirmation_freezes_them(pool: PgPool) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    let unprepared = poll(&state, actor, &path, &saved).await;
    assert_eq!(unprepared["can_publish"], false, "{unprepared}");
    assert!(has_issue(&unprepared, "form_audio_unprepared"));
    assert_eq!(speech.calls.load(Ordering::SeqCst), 0);
    speech.hold_first.store(true, Ordering::SeqCst);
    let url = format!("{path}/publication-preview");
    let start = json!({"base_revision":saved["revision"], "base_lifecycle_revision":1});
    let first = tokio::spawn({
        let state = state.clone();
        let url = url.clone();
        let start = start.clone();
        async move { full_call(&state, actor, "POST", &url, start).await }
    });
    tokio::time::timeout(Duration::from_secs(5), speech.started.notified())
        .await
        .unwrap();
    let mut poll_input = start.clone();
    poll_input["poll_only"] = json!(true);
    let (duplicate, polled) = tokio::join!(
        full_call(&state, actor, "POST", &url, start),
        full_call(&state, actor, "POST", &url, poll_input)
    );
    for (status, result) in [first.await.unwrap(), duplicate, polled] {
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["can_publish"], false, "{result}");
        let issue = result["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|issue| issue["field"] == "form_audio_preparing")
            .expect("preparing issue");
        let regions = &saved["draft"]["form_editor"]["contents"][0]["regional_variants"];
        assert!(
            ["uk", "us"]
                .iter()
                .any(|side| regions[*side]["pronunciations"][0]["id"] == issue["node_id"]),
            "polls must identify the reading currently being prepared: {result}"
        );
    }
    assert_eq!(speech.calls.load(Ordering::SeqCst), 1);
    speech.resume.notify_one();
    let (status, preview) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["can_publish"], true, "{preview}");
    let ready = ready_assets(&pool, actor).await;
    assert_eq!(
        ready.len(),
        2,
        "checking publication must create one official asset for each configured regional voice"
    );
    let by_locale: BTreeMap<_, _> = ready.iter().cloned().collect();
    assert_ne!(by_locale["en-GB"], by_locale["en-US"]);
    let (status, again) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["preview_token"], preview["preview_token"]);
    assert_eq!(ready_assets(&pool, actor).await, ready);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    let command = command(&preview);
    let url = format!("{path}/publications");
    let (status, published) = full_call(&state, actor, "POST", &url, command.clone()).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let (status, replay) = full_call(&state, actor, "POST", &url, command).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(published, replay);
    let (status, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["current"], published);
    let variants =
        &read["current"]["snapshot"]["draft"]["form_editor"]["contents"][0]["regional_variants"];
    let profiles = [
        (&variants["uk"]["spelling_speech"], "en-GB"),
        (
            &variants["us"]["pronunciations"][0]["synthesis"]["us"]["spelling_speech"],
            "en-US",
        ),
    ];
    for (owner, locale) in profiles {
        assert_eq!(
            owner["voice_profile"]["voices"][0]["audio_asset_id"],
            json!(by_locale[locale])
        );
    }
    let refs: Vec<Uuid> = sqlx::query_scalar("SELECT asset_id FROM lexicon_next.publication_audio_references WHERE publication_id=$1 ORDER BY asset_id")
        .bind(Uuid::parse_str(published["id"].as_str().unwrap()).unwrap()).fetch_all(&pool).await.unwrap();
    let mut expected_refs: Vec<_> = by_locale.values().copied().collect();
    expected_refs.sort();
    assert_eq!(refs, expected_refs);
    let remaining_preparations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon_next.form_audio_preparation_assets WHERE entry_id=$1",
    )
    .bind(Uuid::parse_str(saved["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        remaining_preparations, 0,
        "publication now holds all permanent references"
    );
    let (status, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["draft"], saved["draft"]);
    assert_eq!(reopened["revision"], saved["revision"]);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test]
async fn configured_draft_saves_without_generate_permission_but_preview_cannot_publish(
    pool: PgPool,
) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, false).await;
    let (status, result) = completed_check(&state, actor, &path, &saved).await;
    assert!(
        status == StatusCode::FORBIDDEN
            || (status == StatusCode::OK && result["can_publish"] == false),
        "{status} {result}"
    );
    if status == StatusCode::OK {
        assert!(!result["issues"].as_array().unwrap().is_empty());
        let (status, problem) = full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publications"),
            command(&result),
        )
        .await;
        assert!(status.is_client_error(), "{status} {problem}");
    }
    assert_eq!(speech.calls.load(Ordering::SeqCst), 0);
    assert!(ready_assets(&pool, actor).await.is_empty());
}

#[sqlx::test]
async fn another_publisher_retries_only_the_failed_region_and_stale_confirmation_is_rejected(
    pool: PgPool,
) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    speech.fail_after_first.store(true, Ordering::SeqCst);
    let (status, failed) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["can_publish"], false, "{failed}");
    let issue = failed["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["field"] == "form_audio_failed")
        .expect("failed reading");
    let regions = &saved["draft"]["form_editor"]["contents"][0]["regional_variants"];
    assert!(
        ["uk", "us"]
            .iter()
            .any(|side| regions[*side]["pronunciations"][0]["id"] == issue["node_id"]),
        "a failed reading must identify its editable node: {failed}"
    );
    let partial = ready_assets(&pool, actor).await;
    assert_eq!(
        partial.len(),
        1,
        "the first successful region remains reusable"
    );
    let calls_before_retry = speech.calls.load(Ordering::SeqCst);
    let polled = poll(&state, actor, &path, &saved).await;
    assert_eq!(polled["issues"], failed["issues"]);
    assert_eq!(speech.calls.load(Ordering::SeqCst), calls_before_retry);
    // Publishing another author's entry requires a super administrator.
    let retrying_admin = admin(&pool, &[]).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(retrying_admin)
        .execute(&pool)
        .await
        .unwrap();
    let sign = |reader, asset| {
        let state = state.clone();
        async move {
            full_call(
                &state,
                reader,
                "GET",
                &format!("/api/v1/admin/lexicon/audio-assets/{asset}/url"),
                Value::Null,
            )
            .await
            .0
        }
    };
    assert_eq!(
        sign(retrying_admin, partial[0].1).await,
        StatusCode::NOT_FOUND
    );
    speech.fail_after_first.store(false, Ordering::SeqCst);
    let (status, recovered) = completed_check(&state, retrying_admin, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered["can_publish"], true, "{recovered}");
    assert_eq!(ready_assets(&pool, actor).await, partial);
    let new_assets = ready_assets(&pool, retrying_admin).await;
    assert_eq!(new_assets.len(), 1);
    assert_ne!(new_assets[0].0, partial[0].0);
    let prepared: Vec<Uuid> = sqlx::query_scalar("SELECT asset_id FROM lexicon_next.form_audio_preparation_assets WHERE entry_id=$1 ORDER BY asset_id")
        .bind(Uuid::parse_str(saved["id"].as_str().unwrap()).unwrap()).fetch_all(&pool).await.unwrap();
    let mut expected = vec![partial[0].1, new_assets[0].1];
    expected.sort();
    assert_eq!(prepared, expected);
    assert_eq!(speech.calls.load(Ordering::SeqCst), calls_before_retry + 1);
    let unrelated = admin(&pool, PUBLISH).await;
    assert_eq!(sign(unrelated, partial[0].1).await, StatusCode::NOT_FOUND);
    assert_eq!(sign(retrying_admin, partial[0].1).await, StatusCode::OK);
    assert_eq!(sign(actor, new_assets[0].1).await, StatusCode::OK);
    change_uk_rate(&state, actor, &path, &saved, 10).await;
    assert_eq!(sign(actor, new_assets[0].1).await, StatusCode::NOT_FOUND);
    assert_eq!(
        sign(retrying_admin, partial[0].1).await,
        StatusCode::NOT_FOUND
    );
    let calls = speech.calls.load(Ordering::SeqCst);
    let (status, problem) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&recovered),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(speech.calls.load(Ordering::SeqCst), calls);
    let (status, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(read["current"].is_null());
}

#[sqlx::test]
async fn changed_voice_catalog_invalidates_confirmation_for_the_same_draft_revision(pool: PgPool) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    let (status, preview) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["can_publish"], true, "{preview}");
    let before: BTreeMap<_, _> = ready_assets(&pool, actor).await.into_iter().collect();
    sqlx::query("UPDATE speech.voices SET provider_version=provider_version || '-changed' WHERE alias='en-gb-sonianeural'")
        .execute(&pool).await.unwrap();
    let (status, conflict) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    let (status, updated) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["can_publish"], true);
    assert_ne!(updated["preview_token"], preview["preview_token"]);
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&updated),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let regions =
        &published["snapshot"]["draft"]["form_editor"]["contents"][0]["regional_variants"];
    let uk = &regions["uk"]["spelling_speech"]["voice_profile"]["voices"][0]["audio_asset_id"];
    assert!(uk.is_string());
    assert_ne!(*uk, json!(before["en-GB"]));
    assert_eq!(
        regions["us"]["pronunciations"][0]["synthesis"]["us"]["spelling_speech"]["voice_profile"]["voices"]
            [0]["audio_asset_id"],
        json!(before["en-US"])
    );
    assert_eq!(speech.calls.load(Ordering::SeqCst), 3);
}

#[sqlx::test]
async fn editing_during_generation_keeps_the_new_draft_unprepared(pool: PgPool) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    speech.hold_first.store(true, Ordering::SeqCst);
    let url = format!("{path}/publication-preview");
    let (status, running) = full_call(
        &state,
        actor,
        "POST",
        &url,
        json!({"base_revision":saved["revision"],"base_lifecycle_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{running}");
    assert_eq!(running["can_publish"], false);
    tokio::time::timeout(Duration::from_secs(5), speech.started.notified())
        .await
        .unwrap();
    let changed = change_uk_rate(&state, actor, &path, &saved, -10).await;
    speech.resume.notify_one();
    let entry: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let running: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM lexicon_next.form_audio_preparations WHERE entry_id=$1 AND state='running')"
            )
            .bind(entry)
            .fetch_one(&pool)
            .await
            .unwrap();
            if !running {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }).await.expect("the abandoned job should finish");
    let result = poll(&state, actor, &path, &changed).await;
    assert_eq!(result["can_publish"], false, "{result}");
    assert!(has_issue(&result, "form_audio_unprepared"));
    let (status, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["draft"], changed["draft"]);
    let (status, publication) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(publication["current"].is_null());
}

#[sqlx::test]
async fn uploaded_reading_survives_reopen_and_publication_without_synthesis(pool: PgPool) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, false).await;
    use tsz_rust::platform::storage::{ObjectContentType, ObjectKey, PutOptions};
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'speech.upload_audio',$1)")
        .bind(actor).execute(&pool).await.unwrap();
    let store = state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap();
    let upload_path = "/api/v1/admin/lexicon/audio-assets";
    let (status, ticket) = full_call(
        &state,
        actor,
        "POST",
        &format!("{upload_path}/upload-url"),
        json!({"content_type":"audio/mpeg","size":3}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ticket}");
    let key = ObjectKey::parse(ticket["upload"]["key"].as_str().unwrap()).unwrap();
    store
        .put(
            &key,
            b"ID3".to_vec(),
            PutOptions::new(Some(ObjectContentType::parse("audio/mpeg").unwrap())),
        )
        .await
        .unwrap();
    let (status,confirmed)=full_call(&state,actor,"POST",upload_path,json!({"key":key.as_str(),"locale":"en-GB","gender":"female","original_name":"reading.mp3"})).await;
    assert_eq!(status, StatusCode::CREATED, "{confirmed}");
    let mut recording = confirmed["asset"].clone();
    recording["is_default"] = json!(true);
    let mut draft = saved["draft"].clone();
    let regions = &mut draft["form_editor"]["contents"][0]["regional_variants"];
    let uk = &mut regions["uk"]["pronunciations"][0];
    uk["synthesis"] =
        json!({"alphabet":"ipa","ipa":"","ups":"","uk":{"source":"upload","ipa":"","ups":""}});
    uk["audio_assets"] = json!([recording]);
    // Both spelling configurations remain cached while the selected sources are upload/none.
    regions["us"]["pronunciations"][0]["synthesis"]["us"]["source"] = json!("none");
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":saved["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["draft"], saved["draft"]);
    let recording_path =
        "/form_editor/contents/0/regional_variants/uk/pronunciations/0/audio_assets/0/id";
    assert_eq!(
        reopened["draft"].pointer(recording_path),
        Some(&recording["id"])
    );
    let (status, preview) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["can_publish"], true, "{preview}");
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let (status, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(
        read["current"]["snapshot"]["draft"].pointer(recording_path),
        Some(&recording["id"])
    );
    let refs: Vec<Uuid> = sqlx::query_scalar(
        "SELECT asset_id FROM lexicon_next.publication_audio_references WHERE publication_id=$1",
    )
    .bind(Uuid::parse_str(published["id"].as_str().unwrap()).unwrap())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        refs,
        [Uuid::parse_str(recording["id"].as_str().unwrap()).unwrap()]
    );
    assert_eq!(speech.calls.load(Ordering::SeqCst), 0);
    assert!(ready_assets(&pool, actor).await.is_empty());
}

#[sqlx::test]
async fn expired_preparation_releases_unpublished_audio_and_requires_a_new_check(pool: PgPool) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    let (_, prepared) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(prepared["can_publish"], true, "{prepared}");
    let entry = Uuid::parse_str(saved["id"].as_str().unwrap()).unwrap();
    sqlx::query(
        "UPDATE lexicon_next.form_audio_preparations SET heartbeat=now()-interval '8 days' WHERE entry_id=$1",
    ).bind(entry).execute(&pool).await.unwrap();
    sqlx::query(
        "UPDATE lexicon.audio_assets SET created_at=now()-interval '8 days' WHERE created_by_admin_id=$1",
    ).bind(actor).execute(&pool).await.unwrap();

    let store = state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap();
    let removed = tsz_rust::lexicon::audio_assets::reclaim_once(&pool, &store)
        .await
        .unwrap();
    assert_eq!(removed, 2);
    assert!(ready_assets(&pool, actor).await.is_empty());
    let polled = poll(&state, actor, &path, &saved).await;
    assert!(has_issue(&polled, "form_audio_unprepared"), "{polled}");
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test]
async fn historical_phonemes_are_prepared_once_and_frozen(pool: PgPool) {
    let (state, speech, actor, _, _) = configured_draft(&pool, true).await;
    let (path, saved) = fixture(&state, &pool, actor).await;
    let mut draft = saved["draft"].clone();
    let regions = &mut draft["form_editor"]["contents"][0]["regional_variants"];
    for (side, ipa) in [("uk", "sɛntə"), ("us", "sɛntɚ")] {
        regions[side]
            .as_object_mut()
            .unwrap()
            .remove("spelling_speech");
        let reading = &mut regions[side]["pronunciations"][0];
        reading.as_object_mut().unwrap().remove("voice_profile");
        reading["synthesis"] = json!({"alphabet":"ipa","ipa":"","ups":"","use_spelling":false,
            "uk":{"ipa":if side == "uk" {ipa} else {""},"ups":""},
            "us":{"ipa":if side == "us" {ipa} else {""},"ups":""}
        });
    }
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":saved["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(speech.calls.load(Ordering::SeqCst), 0);
    let (status, preview) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["can_publish"], true, "{preview}");
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    let assets = ready_assets(&pool, actor).await;
    let (_, again) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(preview["preview_token"], again["preview_token"]);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    assert_eq!(assets, ready_assets(&pool, actor).await);
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    for (side, _) in [("uk", "en-GB"), ("us", "en-US")] {
        let speech = &published["snapshot"]["draft"]["form_editor"]["contents"][0]["regional_variants"]
            [side]["pronunciations"][0]["synthesis"][side]["ipa_speech"];
        assert!(
            speech["voice_profile"]["voices"][0]["audio_asset_id"].is_string(),
            "{side}: {speech}, content: {}",
            published["snapshot"]["draft"]["form_editor"]["contents"][0]
        );
    }
}

#[sqlx::test]
async fn historical_top_level_phonemes_are_prepared_once_and_frozen(pool: PgPool) {
    let (state, speech, actor, _, _) = configured_draft(&pool, true).await;
    let (path, saved) = fixture(&state, &pool, actor).await;
    let mut draft = saved["draft"].clone();
    let regions = &mut draft["form_editor"]["contents"][0]["regional_variants"];
    for (side, ipa) in [("uk", "sɛntə"), ("us", "sɛntɚ")] {
        regions[side]
            .as_object_mut()
            .unwrap()
            .remove("spelling_speech");
        let reading = &mut regions[side]["pronunciations"][0];
        reading.as_object_mut().unwrap().remove("voice_profile");
        reading["synthesis"] = json!({"alphabet":"ipa","ipa":ipa,"ipa_locale":if side == "uk" {"en-GB"} else {"en-US"},"ups":"","use_spelling":false});
    }
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":saved["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(speech.calls.load(Ordering::SeqCst), 0);
    let (status, preview) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["can_publish"], true, "{preview}");
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    let assets = ready_assets(&pool, actor).await;
    let (_, again) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(preview["preview_token"], again["preview_token"]);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    assert_eq!(assets, ready_assets(&pool, actor).await);
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    for (side, _) in [("uk", "en-GB"), ("us", "en-US")] {
        let speech = &published["snapshot"]["draft"]["form_editor"]["contents"][0]["regional_variants"]
            [side]["pronunciations"][0]["synthesis"][side]["ipa_speech"];
        assert!(
            speech["voice_profile"]["voices"][0]["audio_asset_id"].is_string(),
            "{side}: {speech}, content: {}",
            published["snapshot"]["draft"]["form_editor"]["contents"][0]
        );
    }
}

#[sqlx::test]
async fn assistant_waits_for_form_audio_without_blocking_list_writers(pool: PgPool) {
    use tsz_rust::lexicon_next::assistant_tasks::run_once;
    let (mut state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    speech.hold_first.store(true, Ordering::SeqCst);
    let (status, preview) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        json!({"base_revision":saved["revision"],"base_lifecycle_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(has_issue(&preview, "form_audio_preparing"));
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'sentences.access',$1)").bind(actor).execute(&pool).await.unwrap();
    crate::assistant_tasks::enable(&mut state);
    let task = crate::assistant_tasks::start_job(&state, actor, &saved).await;
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET stage='publication_check',issues=$2 WHERE id=$1")
        .bind(task).bind(&preview["issues"]).execute(&pool).await.unwrap();
    let mut hold = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('lexicon_next.list-writer',0))")
        .execute(&mut *hold)
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), run_once(&state)).await;
    hold.rollback().await.unwrap();
    speech.resume.notify_one();
    assert!(
        result
            .expect("waiting must not need the writer lock")
            .unwrap()
    );
    let (status,issues,token,lease):(String,Value,Option<String>,Option<Uuid>)=sqlx::query_as(
        "SELECT status,issues,preview_token,lease_id FROM lexicon_next.entry_assistant_tasks WHERE id=$1"
    ).bind(task).fetch_one(&pool).await.unwrap();
    assert_eq!(status, "running");
    assert_eq!(issues[0]["field"], "form_audio_preparing");
    assert!(token.is_none() && lease.is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        while sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM lexicon_next.form_audio_preparations WHERE state='running')",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    crate::assistant_tasks::due(&pool, task).await;
    assert!(run_once(&state).await.unwrap());
    let (status, issues, token): (String, Value, Option<String>) = sqlx::query_as(
        "SELECT status,issues,preview_token FROM lexicon_next.entry_assistant_tasks WHERE id=$1",
    )
    .bind(task)
    .fetch_one(&pool)
    .await
    .unwrap();
    // Enabling the assistant requires examples. Finishing audio alone never authorizes publication.
    assert_eq!(status, "needs_attention", "{issues}");
    assert!(
        issues
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["field"] == "sentence_ids")
    );
    assert!(token.is_none());
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test]
async fn text_only_revision_reuses_current_published_form_audio_without_provider(pool: PgPool) {
    let (state, speech, actor, path, saved) = configured_draft(&pool, true).await;
    let (_, prepared) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(prepared["can_publish"], true, "{prepared}");
    let (status, first) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&prepared),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let expected = ready_assets(&pool, actor).await;
    assert_eq!(expected.len(), 2);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    // Legacy snapshots were rendered with another request-ID scheme. A
    // current publication reference plus an equal rendering effect is enough.
    for (_, asset) in &expected {
        sqlx::query("UPDATE lexicon.audio_generations SET request_id=$2 WHERE asset_id=$1")
            .bind(asset)
            .bind(Uuid::now_v7())
            .execute(&pool)
            .await
            .unwrap();
    }

    let mut draft = saved["draft"].clone();
    draft["senses"][0]["definitions"][0]["text"] = json!("A revised meaning.");
    if let Some(content) = draft["senses"][0]["definitions"][0].get_mut("content") {
        content["text"] = json!("A revised meaning.");
    }
    let (status, changed) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision": saved["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let input = json!({"base_revision":changed["revision"], "base_lifecycle_revision":first["lifecycle_revision"], "poll_only":true});
    let (status, preview) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview["can_publish"], true,
        "published audio should be reused: {preview}"
    );
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    let (status, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        reopened["draft"], changed["draft"],
        "read-only preview must not rewrite the draft"
    );
    // Recompute the current effect at confirmation, not simply trust a ready
    // asset ID from the previous preview.
    sqlx::query("UPDATE speech.voices SET provider_version=provider_version || '-changed' WHERE alias='en-gb-sonianeural'")
        .execute(&pool).await.unwrap();
    let (status, _) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    sqlx::query("UPDATE speech.voices SET provider_version=left(provider_version,length(provider_version)-8) WHERE alias='en-gb-sonianeural'")
        .execute(&pool).await.unwrap();
    let (status, preview) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        input,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["can_publish"], true);
    let (status, second) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let ids = sqlx::query_scalar::<_, Uuid>("SELECT asset_id FROM lexicon_next.publication_audio_references WHERE publication_id=$1 ORDER BY asset_id")
        .bind(Uuid::parse_str(second["id"].as_str().unwrap()).unwrap()).fetch_all(&pool).await.unwrap();
    let mut expected_ids: Vec<_> = expected.iter().map(|r| r.1).collect();
    expected_ids.sort();
    assert_eq!(ids, expected_ids);
    assert_eq!(ready_assets(&pool, actor).await, expected);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        second["snapshot"]["draft"]["senses"][0]["definitions"][0]["text"],
        "A revised meaning."
    );

    // A different audio effect must never be accepted by the poll-only path.
    let changed_voice = change_uk_rate(&state, actor, &path, &changed, -20).await;
    let (status, blocked) = full_call(
        &state, actor, "POST", &format!("{path}/publication-preview"),
        json!({"base_revision":changed_voice["revision"], "base_lifecycle_revision":second["lifecycle_revision"], "poll_only":true}),
    ).await;
    assert_eq!(status, StatusCode::OK, "{blocked}");
    assert_eq!(blocked["can_publish"], false, "{blocked}");
    assert!(has_issue(&blocked, "form_audio_unprepared"));
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
}

async fn published_text_revision(
    pool: &PgPool,
) -> (AppState, Arc<LocalSpeech>, Uuid, String, Value, Value) {
    let (state, speech, actor, path, saved) = configured_draft(pool, true).await;
    let (_, prepared) = completed_check(&state, actor, &path, &saved).await;
    assert_eq!(prepared["can_publish"], true, "{prepared}");
    let (status, first) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&prepared),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let mut draft = saved["draft"].clone();
    draft["senses"][0]["definitions"][0]["text"] = json!("An updated definition.");
    if let Some(content) = draft["senses"][0]["definitions"][0].get_mut("content") {
        content["text"] = json!("An updated definition.");
    }
    let (status, changed) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":saved["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    (state, speech, actor, path, first, changed)
}

#[sqlx::test]
async fn failed_or_interrupted_preparation_does_not_prevent_valid_published_reuse(pool: PgPool) {
    let (state, speech, actor, path, first, changed) = published_text_revision(&pool).await;
    let entry: Uuid = serde_json::from_value(changed["id"].clone()).unwrap();
    let revision = changed["revision"].as_i64().unwrap();
    let lifecycle = first["lifecycle_revision"].as_i64().unwrap();
    sqlx::query("INSERT INTO lexicon_next.form_audio_preparations(entry_id,job_id,revision,lifecycle_revision,catalog_key,state,failure)
        SELECT $1,$2,$3,$4,g.revision::text || ':' || COALESCE((SELECT md5(string_agg(to_jsonb(v)::text, ',' ORDER BY v.id)) FROM speech.voices v WHERE v.enabled AND v.provider='azure'),''),'failed','previous attempt failed'
        FROM speech.dubbing_groups g WHERE singleton")
        .bind(entry).bind(Uuid::now_v7()).bind(revision).bind(lifecycle).execute(&pool).await.unwrap();
    let input =
        json!({"base_revision":revision,"base_lifecycle_revision":lifecycle,"poll_only":true});
    let url = format!("{path}/publication-preview");
    let (status, failed) = full_call(&state, actor, "POST", &url, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["can_publish"], true, "{failed}");

    sqlx::query("UPDATE lexicon_next.form_audio_preparations SET state='running',failure=NULL,heartbeat=clock_timestamp()-interval '3 minutes' WHERE entry_id=$1")
        .bind(entry).execute(&pool).await.unwrap();
    let (status, stale) = full_call(&state, actor, "POST", &url, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{stale}");
    assert_eq!(stale["can_publish"], true, "{stale}");

    sqlx::query("UPDATE lexicon_next.form_audio_preparations SET heartbeat=clock_timestamp() WHERE entry_id=$1")
        .bind(entry).execute(&pool).await.unwrap();
    let (status, running) = full_call(&state, actor, "POST", &url, input).await;
    assert_eq!(status, StatusCode::OK, "{running}");
    assert_eq!(running["can_publish"], false, "{running}");
    assert!(has_issue(&running, "form_audio_preparing"));
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test]
async fn registered_test_entry_reuses_its_own_current_published_audio(pool: PgPool) {
    use tsz_rust::{platform::storage::ObjectStorageConfig, test_resources::TestResourcesConfig};
    let (mut state, speech, actor, path, first, changed) = published_text_revision(&pool).await;
    let run = "form-audio-reuse-fixture";
    let entry: Uuid = serde_json::from_value(changed["id"].clone()).unwrap();
    let expected = ready_assets(&pool, actor).await;
    assert_eq!(expected.len(), 2);
    // This SQLx database and its synthetic assets are isolated. Represent a
    // previously published test-run asset without calling any real storage.
    sqlx::query("INSERT INTO lexicon_next.test_resource_runs(run_id,actor_id) VALUES($1,$2)")
        .bind(run)
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::test_resources::register_entry(&mut pool.acquire().await.unwrap(), run, actor, entry)
        .await
        .unwrap();
    for (_, asset) in &expected {
        sqlx::query("UPDATE lexicon.audio_generations SET test_run_id=$2 WHERE asset_id=$1")
            .bind(asset)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE lexicon.audio_assets SET object_key=$2 || object_key WHERE id=$1")
            .bind(asset)
            .bind(format!("temporary-tests/{run}/audio/"))
            .execute(&pool)
            .await
            .unwrap();
    }
    let storage = ObjectStorageConfig::from_pairs(
        [
            ("OBJECT_STORAGE_SPACES", "audio"),
            ("OBJECT_STORAGE_AUDIO_BACKEND", "oss"),
            (
                "OBJECT_STORAGE_AUDIO_OSS_ENDPOINT",
                "https://example.invalid",
            ),
            ("OBJECT_STORAGE_AUDIO_OSS_REGION", "test"),
            ("OBJECT_STORAGE_AUDIO_OSS_BUCKET", "fixture-bucket"),
            ("OBJECT_STORAGE_AUDIO_OSS_ROOT", "/audio"),
            ("OBJECT_STORAGE_AUDIO_OSS_ACCESS_KEY_ID", "fixture-id"),
            (
                "OBJECT_STORAGE_AUDIO_OSS_ACCESS_KEY_SECRET",
                "fixture-secret",
            ),
            ("OBJECT_STORAGE_AUDIO_PRIVACY", "private"),
            ("OBJECT_STORAGE_AUDIO_MAX_OBJECT_SIZE_BYTES", "1024"),
            ("OBJECT_STORAGE_AUDIO_PRESIGN_TTL_SECONDS", "60"),
            ("OBJECT_STORAGE_AUDIO_CACHE_CONTROL", "none"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned())),
    )
    .unwrap();
    let mut pairs = [
        ("TEST_RESOURCES_OSS_ENDPOINT", "https://example.invalid"),
        ("TEST_RESOURCES_OSS_REGION", "test"),
        ("TEST_RESOURCES_OSS_ACCESS_KEY_ID", "fixture-id"),
        ("TEST_RESOURCES_OSS_ACCESS_KEY_SECRET", "fixture-secret"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .to_vec();
    pairs.push(("TEST_RESOURCES_ADMIN_IDS".into(), actor.to_string()));
    state.test_resources = TestResourcesConfig::from_pairs(&pairs, &storage)
        .unwrap()
        .map(Arc::new);
    state.test_resource_purge_enabled = true;
    let headers = [
        ("x-tsz-test-run", run),
        ("x-tsz-next-publications", "v1"),
        ("x-tsz-next-forms", "v1"),
        ("x-tsz-next-grammar", "v1"),
        ("x-tsz-next-dialect-pairs", "v1"),
        ("x-tsz-reading-spelling-speech", "v1"),
    ];
    let input = json!({"base_revision":changed["revision"],"base_lifecycle_revision":first["lifecycle_revision"],"poll_only":true});
    let (status, preview) = request(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        &input,
        &headers,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["can_publish"], true, "{preview}");
    let (status, second) = request(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        &command(&preview),
        &headers,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let ids=sqlx::query_scalar::<_,Uuid>("SELECT asset_id FROM lexicon_next.publication_audio_references WHERE publication_id=$1 ORDER BY asset_id")
        .bind(serde_json::from_value::<Uuid>(second["id"].clone()).unwrap()).fetch_all(&pool).await.unwrap();
    let mut expected_ids: Vec<_> = expected.iter().map(|x| x.1).collect();
    expected_ids.sort();
    assert_eq!(ids, expected_ids);
    assert_eq!(speech.calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test]
async fn prepared_audio_excludes_a_sentence_with_the_same_id_as_a_reading(pool: PgPool) {
    let (state, _, actor, path, saved) = configured_draft(&pool, true).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let mut draft = saved["draft"].clone();
    let collision =
        draft["form_editor"]["pos"][0]["forms"][0]["regional_bindings"]["uk"]["pronunciations"][0]
            ["id"]
            .clone();
    let mut variant = sentence_variant("en-GB", "zh-Hans", "The centre of the square.");
    let recording = sentence_requirements::recording(&state, &pool, actor, "en-GB").await;
    variant["audio_assets"] = json!([recording]);
    draft["senses"][0]["sentence_ids"] = json!([collision]);
    let (status,updated)=full_call(&state,actor,"PUT",&path,json!({"expected_revision":saved["revision"],"draft":draft,"sentence_changes":[{"id":collision,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":variant}]})).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (status, ready) = completed_check(&state, actor, &path, &updated).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["can_publish"], true, "{ready}");
    let (status, preview) = request(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        &json!({"base_revision":updated["revision"],"base_lifecycle_revision":1,"poll_only":true}),
        &[("x-tsz-next-form-audio-preview", "v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let clips = preview["prepared_form_audio"].as_array().unwrap();
    let expected: BTreeMap<_, _> = ready_assets(&pool, actor).await.into_iter().collect();
    let uk: Vec<_> = clips
        .iter()
        .filter(|c| c["locale"] == "en-GB")
        .map(|c| &c["asset_id"])
        .collect();
    assert_eq!(uk, vec![&json!(expected["en-GB"])], "{clips:?}");
}

#[sqlx::test]
async fn prepared_audio_does_not_grant_cross_account_access_to_test_batches(pool: PgPool) {
    let (state, _, owner, path, saved) = configured_draft(&pool, true).await;
    let (status, check) = completed_check(&state, owner, &path, &saved).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(check["can_publish"], true, "{check}");
    let reader = admin(&pool, &[]).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
    let assets = ready_assets(&pool, owner).await;
    let asset = assets[0].1;
    let url = format!("/api/v1/admin/lexicon/audio-assets/{asset}/url");
    assert_eq!(
        full_call(&state, reader, "GET", &url, Value::Null).await.0,
        StatusCode::OK
    );
    // Reuse the synthetic SQLx fixture as a batch-owned preparation. Even an
    // unrelated super admin must not acquire access via the receipt.
    let run = "isolated-prepared-audio";
    let entry: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    sqlx::query("INSERT INTO lexicon_next.test_resource_runs(run_id,actor_id) VALUES($1,$2)")
        .bind(run)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::test_resources::register_entry(&mut pool.acquire().await.unwrap(), run, owner, entry)
        .await
        .unwrap();
    for (_, id) in assets {
        sqlx::query("UPDATE lexicon.audio_generations SET test_run_id=$2 WHERE asset_id=$1")
            .bind(id)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
    }
    assert_eq!(
        full_call(&state, reader, "GET", &url, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        full_call(&state, owner, "GET", &url, Value::Null).await.0,
        StatusCode::OK
    );
}
