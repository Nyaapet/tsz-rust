use super::*;
const BATCHES: &str = "/api/v1/admin/dictation-batches";
#[sqlx::test]
async fn dictation_batch_is_super_admin_only_and_create_is_idempotent(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = publisher(&pool).await;
    let request = json!({"request_id":Uuid::now_v7(),"items":[{"source_id":"42","entry_id":Uuid::now_v7(),"publication_id":Uuid::now_v7(),"sentence_id":Uuid::now_v7(),"sense_id":Uuid::now_v7(),"accent":"uk","min_level":"A1","sentence":"Read it.","answer":"Read"}]});
    assert_eq!(
        full_call(&state, actor, "POST", BATCHES, request.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let (status, b) = full_call(&state, actor, "POST", BATCHES, request.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{b}");
    assert_eq!(b["state"], "draft");
    assert_eq!(
        full_call(&state, actor, "POST", BATCHES, request.clone())
            .await
            .1["id"],
        b["id"]
    );
    let mut altered = request;
    altered["items"][0]["min_level"] = json!("C1");
    assert_eq!(
        full_call(&state, actor, "POST", BATCHES, altered).await.0,
        StatusCode::CONFLICT
    );
}
use tsz_rust::speech::{SpeechError, SpeechProvider, SynthesisRequest, SynthesizedAudio};

struct FixtureProvider(Vec<u8>);

#[async_trait::async_trait]
impl SpeechProvider for FixtureProvider {
    fn provider_name(&self) -> &'static str {
        "azure"
    }
    async fn synthesize(&self, _: &SynthesisRequest) -> Result<SynthesizedAudio, SpeechError> {
        Ok(SynthesizedAudio {
            bytes: self.0.clone(),
            content_type: "audio/mpeg",
            provider_request_id: None,
        })
    }
}

async fn setup(pool: &PgPool, actor: Uuid, dual: bool) -> (AppState, Vec<Value>) {
    let space = StorageSpace::parse("audio").unwrap();
    let storage = MemoryAdapter::object_store(
        space,
        StoragePolicy::new(
            StoragePrivacy::Private,
            64000,
            Duration::from_secs(60),
            None,
        )
        .unwrap(),
    );
    let mut state = AppState::for_test(pool.clone());
    state.object_storage = StorageRegistry::from_stores([storage]).unwrap();
    let mut wave = Vec::new();
    wave.extend(b"RIFF");
    wave.extend(16036u32.to_le_bytes());
    wave.extend(b"WAVEfmt ");
    wave.extend(16u32.to_le_bytes());
    wave.extend(1u16.to_le_bytes());
    wave.extend(1u16.to_le_bytes());
    wave.extend(8000u32.to_le_bytes());
    wave.extend(16000u32.to_le_bytes());
    wave.extend(2u16.to_le_bytes());
    wave.extend(16u16.to_le_bytes());
    wave.extend(b"data");
    wave.extend(16000u32.to_le_bytes());
    for i in 0..8000 {
        wave.extend(if i % 20 < 10 { 1200i16 } else { -1200i16 }.to_le_bytes());
    }
    state.speech_provider = Some(Arc::new(FixtureProvider(wave)));
    let version = Uuid::now_v7();
    sqlx::query("INSERT INTO speech.voices(id,alias,provider,provider_voice_id,locale,accent,gender,styles,provider_version) VALUES($1,'batch-sonia','azure','en-GB-SoniaNeural','en-GB','gb','female','[]','fixture')")
        .bind(Uuid::now_v7()).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO speech.voices(id,alias,provider,provider_voice_id,locale,accent,gender,styles,provider_version) VALUES($1,'batch-andrew','azure','en-US-AndrewMultilingualNeural','en-US','us','male','[]','fixture')")
        .bind(Uuid::now_v7()).execute(pool).await.unwrap();
    sqlx::query("UPDATE speech.dubbing_groups SET groups=$1||groups WHERE singleton")
        .bind(json!([{"id":Uuid::now_v7(),"name":"Example","revision":1,"is_global":false,"areas":["example"],
            "uk":[{"id":version,"name":"Natural","selected":true,"voice_alias":"batch-sonia",
                "parameters":{"rate_percent":0,"pitch_semitones":0,"volume_percent":90}}],
            "us":[{"id":Uuid::now_v7(),"name":"Natural","selected":true,"voice_alias":"batch-andrew",
                "parameters":{"rate_percent":0,"pitch_semitones":0,"volume_percent":90}}]}]))
        .execute(pool).await.unwrap();

    let mut rows = Vec::new();
    for (number, text) in ["Meet at the centre.", "The centre is open."]
        .into_iter()
        .enumerate()
    {
        let (path, saved) = fixture(&state, pool, actor).await;
        let example = variant("en-GB", text, vec![translation("在中心见。")], vec![]);
        let sentence = add_example(&state, actor, &example).await;
        if dual && number == 0 {
            let us = variant(
                "en-US",
                "Meet at the center.",
                vec![translation("在中心见。")],
                vec![],
            );
            edit_example(&state, actor, sentence, 1, &us).await;
        }
        let mut draft = saved["draft"].clone();
        draft["senses"][0]["sentence_ids"] = json!([sentence]);
        assert_eq!(
            full_call(
                &state,
                actor,
                "PUT",
                &path,
                json!({"expected_revision":2,"draft":draft})
            )
            .await
            .0,
            StatusCode::OK
        );
        let preview = checked(&state, actor, &path, 3, 1).await;
        let (status, old) = full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publications"),
            command(&preview),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{old}");
        rows.push(
            json!({"source_id":number.to_string(),"entry_id":saved["id"],"publication_id":old["id"],
        "sense_id":draft["senses"][0]["id"],"sentence_id":sentence,"accent":"uk","sentence":text,
        "answer":"centre","min_level":"A1"}),
        );
        if dual && number == 0 {
            let mut us = rows[0].clone();
            us["source_id"] = json!("US");
            us["sentence"] = json!("Meet at the center.");
            us["accent"] = json!("us");
            us["answer"] = json!("center");
            rows.push(us);
        }
    }

    (state, rows)
}
#[sqlx::test]
async fn dictation_batch_requires_review_then_auto_publishes_and_imports(pool: PgPool) {
    let actor = publisher(&pool).await;
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES ($1,'speech.generate',$1)")
        .bind(actor).execute(&pool).await.unwrap();
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let (state, rows) = setup(&pool, actor, true).await;
    let (status, draft) = full_call(
        &state,
        actor,
        "POST",
        BATCHES,
        json!({"request_id":Uuid::now_v7(),"items":rows}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let path = format!("{BATCHES}/{}", draft["id"].as_str().unwrap());
    let post = |action: &str, body: Value| {
        let state = state.clone();
        let url = format!("{path}/{action}");
        async move { full_call(&state, actor, "POST", &url, body).await }
    };
    assert_eq!(post("preflight", Value::Null).await.0, StatusCode::OK);
    let advance = |goal: &'static str| {
        let state = state.clone();
        let path = path.clone();
        async move {
            for _ in 0..15 {
                let (_, item) = full_call(&state, actor, "GET", &path, Value::Null).await;
                if item["state"] == goal {
                    return item;
                }
                assert!(item["error"].is_null(), "{item}");
                tsz_rust::dictation_batches::run_once(&state).await.unwrap();
            }
            panic!("did not reach {goal}")
        }
    };
    let ready = advance("ready").await;
    assert_eq!(ready["entry_count"], 2);
    assert_eq!(ready["generated"], 0);
    let mut approval = json!({"manifest_hash":ready["manifest_hash"],"max_characters":1});
    assert_eq!(
        post("approve", approval.clone()).await.0,
        StatusCode::CONFLICT
    );
    approval["max_characters"] = ready["quoted_characters"].clone();
    assert_eq!(post("approve", approval.clone()).await.0, StatusCode::OK);
    assert_eq!(post("approve", approval).await.0, StatusCode::CONFLICT);
    assert_eq!(post("pause", Value::Null).await.0, StatusCode::OK);
    assert!(!tsz_rust::dictation_batches::run_once(&state).await.unwrap());
    assert_eq!(post("resume", Value::Null).await.0, StatusCode::OK);
    let waiting = advance("review").await;
    assert_eq!(waiting["published"], 0);
    assert_eq!(waiting["spent_characters"], ready["quoted_characters"]);
    let reviews: Vec<_> = waiting["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| json!({"item_id":item["id"],"sha256":item["sha256"],"accepted":true}))
        .collect();
    let mut wrong = reviews.clone();
    wrong[1]["sha256"] = json!("a".repeat(64));
    assert_eq!(
        post("review", json!({"items":wrong})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(advance("review").await["accepted"], 0);
    assert_eq!(
        post("review", json!({"items":[reviews[0]]})).await.1["state"],
        "review"
    );
    assert_eq!(
        post("review", json!({"items":[reviews[1],reviews[2]]}))
            .await
            .1["state"],
        "publishing"
    );
    let done = advance("completed").await;
    assert_eq!(done["published"], 2);
    assert_eq!(done["imported"], 3);
    assert_eq!(
        done["items"][0]["publication_id"],
        done["items"][1]["publication_id"]
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT revision FROM lexicon_next.sentences WHERE id=$1::text::uuid"
        )
        .bind(
            done["items"][0]["candidate"]["sentence_id"]
                .as_str()
                .unwrap()
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        3
    );
    assert_eq!(post("resume", Value::Null).await.0, StatusCode::CONFLICT);
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM learning_dictation_materials m JOIN learning_source.next_entries e ON e.current_publication_id=m.publication_id WHERE m.enabled").fetch_one(&pool).await.unwrap(),3);
}

#[sqlx::test]
async fn dictation_batch_expiry_rotates_approval_and_revocation_is_terminal(pool: PgPool) {
    let actor = publisher(&pool).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let (state, rows) = setup(&pool, actor, false).await;
    let (_, draft) = full_call(
        &state,
        actor,
        "POST",
        BATCHES,
        json!({"request_id":Uuid::now_v7(),"items":rows}),
    )
    .await;
    let id = draft["id"].as_str().unwrap();
    let path = format!("{BATCHES}/{id}");
    let post = |action: &str, body: Value| {
        let state = state.clone();
        let url = format!("{path}/{action}");
        async move { full_call(&state, actor, "POST", &url, body).await }
    };
    post("preflight", Value::Null).await;
    for _ in 0..3 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let (_, batch) = full_call(&state, actor, "GET", &path, Value::Null).await;
    let mut approval = json!({"manifest_hash":batch["manifest_hash"],"max_characters":500});
    let (left, right) = tokio::join!(
        post("approve", approval.clone()),
        post("approve", approval.clone())
    );
    let mut codes = [left.0.as_u16(), right.0.as_u16()];
    codes.sort();
    assert_eq!(codes, [200, 409], "{batch}");
    sqlx::query("UPDATE dictation_batches SET expires_at=now()-interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    let (_, expired) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(expired["state"], "expired");
    assert_eq!(
        post("approve", approval.clone()).await.0,
        StatusCode::CONFLICT
    );
    approval["manifest_hash"] = expired["manifest_hash"].clone();
    assert_eq!(post("approve", approval).await.1["state"], "generating");
    sqlx::query("UPDATE admins SET permission_version=permission_version+1 WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    let (_, paused) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["spent_characters"], 0);
    assert_eq!(post("resume", Value::Null).await.0, StatusCode::CONFLICT);
    assert_eq!(post("revoke", Value::Null).await.1["state"], "revoked");
    assert_eq!(post("resume", Value::Null).await.0, StatusCode::CONFLICT);
    assert!(!tsz_rust::dictation_batches::run_once(&state).await.unwrap());
}

async fn approved(pool: &PgPool) -> (AppState, Uuid, String) {
    let actor = publisher(pool).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(pool)
        .await
        .unwrap();
    let (state, rows) = setup(pool, actor, false).await;
    let (_, draft) = full_call(
        &state,
        actor,
        "POST",
        BATCHES,
        json!({"request_id":Uuid::now_v7(),"items":rows}),
    )
    .await;
    let path = format!("{BATCHES}/{}", draft["id"].as_str().unwrap());
    let post = |action: &str, body: Value| {
        let state = state.clone();
        let url = format!("{path}/{action}");
        async move { full_call(&state, actor, "POST", &url, body).await }
    };
    post("preflight", Value::Null).await;
    for _ in 0..3 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let (_, batch) = full_call(&state, actor, "GET", &path, Value::Null).await;
    let approval =
        json!({"manifest_hash":batch["manifest_hash"],"max_characters":batch["quoted_characters"]});
    assert_eq!(post("approve", approval).await.0, StatusCode::OK);
    (state, actor, path)
}

#[sqlx::test]
async fn dictation_batch_preserves_review_assets_until_revocation(pool: PgPool) {
    let (state, actor, path) = approved(&pool).await;
    for _ in 0..3 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let storage = state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap();
    let assets=sqlx::query("UPDATE lexicon.audio_assets SET created_at=now()-interval '9 days' WHERE id IN (SELECT asset_id FROM dictation_batch_items)").execute(&pool).await.unwrap();
    assert_eq!(assets.rows_affected(), 2);
    assert_eq!(
        tsz_rust::lexicon::audio_assets::reclaim_once(&pool, &storage)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/revoke"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        tsz_rust::lexicon::audio_assets::reclaim_once(&pool, &storage)
            .await
            .unwrap(),
        2
    );
}

#[sqlx::test]
async fn dictation_batch_reserves_unknown_spend_and_refuses_excess_before_provider(pool: PgPool) {
    let (state, actor, path) = approved(&pool).await;
    // Model a lost provider response with its reservation already committed.
    sqlx::query("UPDATE dictation_batches SET spent_characters=max_characters,lease_token=gen_random_uuid(),lease_until=now()-interval '1 minute'").execute(&pool).await.unwrap();
    tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    let (_, paused) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["generated"], 0);
    assert_eq!(paused["spent_characters"], paused["max_characters"]);
    assert!(
        paused["error"].as_str().unwrap().contains("预算"),
        "{paused}"
    );
}

#[sqlx::test]
async fn dictation_batch_pauses_on_draft_drift_without_spending(pool: PgPool) {
    let (state, actor, path) = approved(&pool).await;
    sqlx::query("UPDATE lexicon_next.sentences SET revision=revision+1")
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    let (_, paused) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["spent_characters"], 0);
    assert_eq!(paused["published"], 0);
}

async fn preflight_one(state: &AppState, actor: Uuid, item: &Value) -> (String, Value) {
    let (status, draft) = full_call(
        state,
        actor,
        "POST",
        BATCHES,
        json!({"request_id":Uuid::now_v7(),"items":[item]}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let path = format!("{BATCHES}/{}", draft["id"].as_str().unwrap());
    assert_eq!(
        full_call(
            state,
            actor,
            "POST",
            &format!("{path}/preflight"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    for _ in 0..2 {
        tsz_rust::dictation_batches::run_once(state).await.unwrap();
    }
    let (_, batch) = full_call(state, actor, "GET", &path, Value::Null).await;
    (path, batch)
}

#[sqlx::test]
async fn dictation_batch_blocks_unusable_answers_before_approval(pool: PgPool) {
    let actor = publisher(&pool).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let (state, mut rows) = setup(&pool, actor, false).await;
    for answer in ["cent", "Meet"] {
        rows[0]["answer"] = json!(answer);
        let (_, batch) = preflight_one(&state, actor, &rows[0]).await;
        assert_eq!(batch["state"], "blocked", "{answer}");
        assert!(batch["manifest_hash"].is_null());
        assert_eq!(batch["spent_characters"], 0);
    }
}

#[sqlx::test]
async fn dictation_batch_blocks_republishing_an_enabled_previous_accent(pool: PgPool) {
    let actor = publisher(&pool).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let (state, mut rows) = setup(&pool, actor, true).await;
    let (path, ready) = preflight_one(&state, actor, &rows[0]).await;
    assert_eq!(ready["state"], "ready", "{ready}");
    let approval =
        json!({"manifest_hash":ready["manifest_hash"],"max_characters":ready["quoted_characters"]});
    assert_eq!(
        full_call(&state, actor, "POST", &format!("{path}/approve"), approval)
            .await
            .0,
        StatusCode::OK
    );
    for _ in 0..2 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let (_, review) = full_call(&state, actor, "GET", &path, Value::Null).await;
    let clip = &review["items"][0];
    let verdict = json!({"items":[{"item_id":clip["id"],"sha256":clip["sha256"],"accepted":true}]});
    assert_eq!(
        full_call(&state, actor, "POST", &format!("{path}/review"), verdict)
            .await
            .0,
        StatusCode::OK
    );
    for _ in 0..3 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let (_, done) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(done["state"], "completed", "{done}");
    rows[1]["publication_id"] = done["items"][0]["publication_id"].clone();
    let (_, second) = preflight_one(&state, actor, &rows[1]).await;
    assert_eq!(second["state"], "blocked");
    assert_eq!(second["spent_characters"], 0);
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM learning_dictation_materials m JOIN learning_source.next_entries e ON e.current_publication_id=m.publication_id WHERE m.enabled").fetch_one(&pool).await.unwrap(),1);
}

#[sqlx::test]
async fn dictation_auto_review_reuses_assets_and_registers_by_entry(pool: PgPool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let actor = publisher(&pool).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let (mut state, rows) = setup(&pool, actor, true).await;
    let (status, batch) = full_call(
        &state,
        actor,
        "POST",
        BATCHES,
        json!({"request_id":Uuid::now_v7(),"items":rows}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    let id = Uuid::parse_str(batch["id"].as_str().unwrap()).unwrap();
    let path = format!("{BATCHES}/{id}");
    let call = |state: &AppState, method: &'static str, action: &'static str, body: Value| {
        let app = state.clone();
        let path = format!("{path}{action}");
        async move { full_call(&app, actor, method, &path, body).await }
    };
    assert_eq!(
        call(&state, "POST", "/preflight", Value::Null).await.0,
        StatusCode::OK
    );
    for _ in 0..3 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let ready = call(&state, "GET", "", Value::Null).await.1;
    assert_eq!(ready["state"], "ready", "{ready}");
    let budget = ready["quoted_characters"].clone();
    assert_eq!(
        call(
            &state,
            "POST",
            "/approve",
            json!({"manifest_hash":ready["manifest_hash"],"max_characters":budget})
        )
        .await
        .0,
        StatusCode::OK
    );
    for _ in 0..4 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let before = call(&state, "GET", "", Value::Null).await.1;
    assert_eq!(before["state"], "review", "{before}");
    assert!(!tsz_rust::dictation_batches::run_once(&state).await.unwrap());

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let recognizer = axum::Router::new().route(
        "/speech",
        axum::routing::post(move |body: axum::body::Bytes| {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(&body[..4], b"RIFF");
                let text = [
                    "meet at the centre",
                    "meet at the center",
                    "unknown sentence",
                ][n];
                axum::Json(json!({
                    "RecognitionStatus": "Success",
                    "NBest": [{"Lexical": text, "Confidence": 0.96}]
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, recognizer).await.unwrap() });
    state.follow_along_speech = Some(Arc::new(
        tsz_rust::speech::follow_along::FollowAlongSpeech::dictation_fixture(address),
    ));
    state.dictation_auto_review_batch = Some(Uuid::now_v7());
    assert!(!tsz_rust::dictation_batches::run_once(&state).await.unwrap());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    state.dictation_auto_review_batch = Some(id);
    for _ in 0..2 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    sqlx::raw_sql(
        "CREATE FUNCTION fail_dictation_import() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'isolated transient failure'; END $$;
         CREATE TRIGGER fixture_import_failure BEFORE INSERT ON learning_dictation_materials
         FOR EACH ROW EXECUTE FUNCTION fail_dictation_import();",
    )
    .execute(&pool)
    .await
    .unwrap();
    tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    let paused = call(&state, "GET", "", Value::Null).await.1;
    assert_eq!(paused["state"], "paused", "{paused}");
    assert_eq!(paused["accepted"], 2);
    assert_eq!(paused["published"], 0);
    sqlx::query("DROP TRIGGER fixture_import_failure ON learning_dictation_materials")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&state, "POST", "/resume", Value::Null).await.0,
        StatusCode::OK
    );
    for _ in 0..8 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let partial = call(&state, "GET", "", Value::Null).await.1;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(partial["state"], "review", "{partial}");
    assert_eq!(partial["generated"], 3);
    assert_eq!(partial["spent_characters"], budget);
    assert_eq!(partial["published"], 1);
    assert_eq!(partial["imported"], 2);
    assert_eq!(partial["items"][2]["publication_id"], Value::Null);
    assert!(partial["items"][2]["error"].is_string(), "{partial}");
    for (left, right) in partial["items"]
        .as_array()
        .unwrap()
        .iter()
        .zip(before["items"].as_array().unwrap())
    {
        assert_eq!(left["asset_id"], right["asset_id"]);
        assert_eq!(left["sha256"], right["sha256"]);
    }
    // An already registered entry can leave the current catalogue while
    // another entry in the same batch is still waiting for a decision.
    let first: (i64, i64) =
        sqlx::query_as("SELECT revision,lifecycle_revision FROM lexicon_next.entries WHERE id=$1")
            .bind(Uuid::parse_str(rows[0]["entry_id"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    let (status, archived) = full_call(
        &state,
        actor,
        "POST",
        "/workspace/commands",
        json!({"request_id":Uuid::now_v7(),"action":"archive","items":[{
            "entry_id":rows[0]["entry_id"],"base_revision":first.0,"base_lifecycle_revision":first.1
        }]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    state.dictation_auto_review_batch = None;
    let item = &partial["items"][2];
    assert_eq!(
        call(
            &state,
            "POST",
            "/review",
            json!({"items":[{
                "item_id":item["id"],"sha256":item["sha256"],"accepted":true
            }]})
        )
        .await
        .0,
        StatusCode::OK
    );
    for _ in 0..3 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let done = call(&state, "GET", "", Value::Null).await.1;
    assert_eq!(done["state"], "completed", "{done}");
    assert_eq!(done["imported"], 1);
    assert_eq!(done["spent_characters"], budget);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_dictation_materials")
            .fetch_one(&pool)
            .await
            .unwrap(),
        3,
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    server.abort();
}

#[sqlx::test]
async fn dictation_bulk_approval_is_atomic_scoped_and_replay_safe(pool: PgPool) {
    let actor = publisher(&pool).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let (mut state, rows) = setup(&pool, actor, false).await;
    let endpoint = "/api/v1/admin/dictation-bulk-approval";
    assert_eq!(
        full_call(&state, actor, "GET", endpoint, Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let mut ids = Vec::new();
    for row in rows {
        let (status, b) = full_call(
            &state,
            actor,
            "POST",
            BATCHES,
            json!({"request_id":Uuid::now_v7(),"items":[row]}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{b}");
        let id = Uuid::parse_str(b["id"].as_str().unwrap()).unwrap();
        ids.push(id);
        let url = format!("{BATCHES}/{id}/preflight");
        assert_eq!(
            full_call(&state, actor, "POST", &url, Value::Null).await.0,
            StatusCode::OK
        );
    }
    for _ in 0..4 {
        tsz_rust::dictation_batches::run_once(&state).await.unwrap();
    }
    let max: i64 = sqlx::query_scalar(
        "SELECT sum((quoted_characters * 11 + 9) / 10)::bigint FROM dictation_batches WHERE id=ANY($1)",
    ).bind(&ids).fetch_one(&pool).await.unwrap();
    state.dictation_bulk_approval = Some(
        tsz_rust::dictation_batches::model::DictationBulkScope::new(ids.clone(), max).unwrap(),
    );
    let (status, plan) = full_call(&state, actor, "GET", endpoint, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["approved"], false);
    assert_eq!(plan["max_characters"], max);
    let reviewer = publisher(&pool).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(reviewer)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        full_call(&state, reviewer, "GET", endpoint, Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let request = json!({"manifest_hash":plan["manifest_hash"],"max_characters":max});
    let (bad, _) = full_call(
        &state,
        actor,
        "POST",
        endpoint,
        json!({"manifest_hash":plan["manifest_hash"],"max_characters":max+1}),
    )
    .await;
    assert_eq!(bad, StatusCode::CONFLICT);
    sqlx::query("UPDATE dictation_batches SET state='draft' WHERE id=$1")
        .bind(ids[1])
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        full_call(&state, actor, "POST", endpoint, request.clone())
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM dictation_batch_authorizations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE dictation_batches SET state='ready' WHERE id=$1")
        .bind(ids[1])
        .execute(&pool)
        .await
        .unwrap();
    let (one, two) = tokio::join!(
        full_call(&state, actor, "POST", endpoint, request.clone()),
        full_call(&state, actor, "POST", endpoint, request.clone()),
    );
    assert_eq!(one.0, StatusCode::OK, "{}", one.1);
    assert_eq!(two.0, StatusCode::OK, "{}", two.1);
    assert_eq!(one.1, two.1);
    assert_eq!(one.1["approved"], true);
    assert_eq!(sqlx::query_as::<_, (i64,i64)>(
        "SELECT count(*),sum(max_characters)::bigint FROM dictation_batch_authorizations WHERE batch_id=ANY($1)"
    ).bind(&ids).fetch_one(&pool).await.unwrap(),(2,max));
    assert_eq!(sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM dictation_batch_events WHERE kind='bulk_approved' AND batch_id=ANY($1)"
    ).bind(&ids).fetch_one(&pool).await.unwrap(),2);
    assert_eq!(sqlx::query_scalar::<_,i64>(
        "SELECT count(*) FROM dictation_batches WHERE id=ANY($1) AND state='generating' AND spent_characters=0"
    ).bind(&ids).fetch_one(&pool).await.unwrap(),2);

    // The configured cohort schedules on the bulk receipt, even though the
    // original single-batch flag is off. An unavailable recognizer leaves the
    // audio in place for a human instead of sending a second synthesis request.
    for _ in 0..6 {
        assert!(tsz_rust::dictation_batches::run_once(&state).await.unwrap());
    }
    assert!(!tsz_rust::dictation_batches::run_once(&state).await.unwrap());
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT
           (SELECT count(*) FROM dictation_batch_items WHERE batch_id=ANY($1) AND asset_id IS NOT NULL),
           (SELECT count(*) FROM dictation_batch_events WHERE batch_id=ANY($1) AND kind='reserved'),
           (SELECT count(*) FROM dictation_batch_events WHERE batch_id=ANY($1) AND kind='auto_review_result')",
    ).bind(&ids).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (2, 2, 2));
}
