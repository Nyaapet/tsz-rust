use super::*;
use crate::publications::{fixture, full_call};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tsz_rust::{
    platform::storage::{
        MemoryAdapter, ObjectKey, PutOptions, StoragePolicy, StoragePrivacy, StorageRegistry,
        StorageSpace,
    },
    speech::{SpeechError, SpeechErrorKind, SpeechProvider, SynthesisRequest, SynthesizedAudio},
};

#[derive(Default)]
struct LocalSpeech {
    calls: Mutex<Vec<(String, String)>>,
    fail_fifth: AtomicBool,
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl SpeechProvider for LocalSpeech {
    fn provider_name(&self) -> &'static str {
        "azure"
    }
    async fn synthesize(
        &self,
        request: &SynthesisRequest,
    ) -> Result<SynthesizedAudio, SpeechError> {
        let call = {
            let mut calls = self.calls.lock().unwrap();
            calls.push((
                request.voice().locale().into(),
                request.content().text.clone(),
            ));
            calls.len()
        };
        if self.hold.load(Ordering::SeqCst) {
            self.entered.notify_one();
            tokio::time::timeout(Duration::from_secs(8), self.resume.notified())
                .await
                .unwrap();
        }
        if call == 5 && self.fail_fifth.load(Ordering::SeqCst) {
            return Err(SpeechError::new(SpeechErrorKind::Unavailable, None));
        }
        Ok(SynthesizedAudio {
            bytes: b"ID3-example-assistant-test".to_vec(),
            content_type: "audio/mpeg",
            provider_request_id: None,
        })
    }
}

async fn setup(
    pool: &PgPool,
) -> (
    AppState,
    Arc<LocalSpeech>,
    Uuid,
    String,
    Value,
    tokio::task::JoinHandle<()>,
) {
    let mut grants = GRANTS.to_vec();
    grants.extend(["words.publish", "sentences.publish", "speech.generate"]);
    let actor = admin(pool, &grants).await;
    let mut state = AppState::for_test(pool.clone());
    let (_, server) = fake_agent(&mut state, FakeOutcome::NoChanges).await;
    let speech = Arc::new(LocalSpeech::default());
    state.speech_provider = Some(speech.clone());
    state.object_storage = StorageRegistry::from_stores([MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(
            StoragePrivacy::Private,
            65536,
            Duration::from_secs(60),
            None,
        )
        .unwrap(),
    )])
    .unwrap();
    tsz_rust::speech::preview::PreviewRepository::new(pool.clone())
        .ensure_catalog_voices()
        .await
        .unwrap();
    let (path, entry) = fixture(&state, pool, actor).await;
    (state, speech, actor, path, entry, server)
}

fn variant(locale: &str, text: &str) -> Value {
    json!({"id":Uuid::now_v7(),"locale":locale,"level":"A1","content":{"version":2,"text":text,"annotations":[]},
        "translations":[{"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency","content":{"version":2,"text":"他们在中心见面。","annotations":[]}}]})
}

async fn example(state: &AppState, actor: Uuid, gb: &Value, us: Option<&Value>) -> Uuid {
    let id = Uuid::now_v7();
    let (status,body)=full_call(state,actor,"POST","/sentences",json!({"id":id,"target_language":"en","target_locale":"en-GB","medium_locale":"zh-Hans","variant":gb})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    if let Some(us) = us {
        let (status,body)=full_call(state,actor,"PUT",&format!("/sentences/{id}"),json!({"expected_revision":1,"target_locale":"en-US","medium_locale":"zh-Hans","variant":us})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    id
}

async fn attach(state: &AppState, actor: Uuid, path: &str, entry: &Value, ids: &[Uuid]) -> Value {
    let mut draft = entry["draft"].clone();
    draft["senses"][0]["sentence_ids"] = json!(ids);
    let (status, saved) = full_call(
        state,
        actor,
        "PUT",
        path,
        json!({"expected_revision":entry["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    saved
}

async fn reach(state: &AppState, actor: Uuid, entry: &Value, id: Uuid, expected: &str) -> Value {
    for _ in 0..20 {
        due(&state.pool, id).await;
        run_once(state).await.unwrap();
        let (code, view) = task_request(
            state,
            actor,
            entry,
            "/assistant-tasks/latest",
            "GET",
            Value::Null,
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{view}");
        let task = &view["task"];
        if task["status"] == expected {
            return task.clone();
        }
        assert!(
            matches!(task["status"].as_str(), Some("queued" | "running")),
            "{task}"
        );
    }
    panic!("assistant did not reach {expected}");
}

#[sqlx::test]
async fn assistant_audio_preserves_four_successful_renditions_and_retries_only_the_fifth(
    pool: PgPool,
) {
    let (state, speech, actor, path, entry, server) = setup(&pool).await;
    speech.fail_fifth.store(true, Ordering::SeqCst);
    let first = "They met in the centre after lunch.";
    let second = "The centre is open every afternoon.";
    let a = example(
        &state,
        actor,
        &variant("en-GB", first),
        Some(&variant("en-US", first)),
    )
    .await;
    let b = example(
        &state,
        actor,
        &variant("en-GB", second),
        Some(&variant("en-US", second)),
    )
    .await;
    let c = example(
        &state,
        actor,
        &variant("en-GB", "She waited outside the centre."),
        None,
    )
    .await;
    let saved = attach(&state, actor, &path, &entry, &[a, b, c]).await;
    let id = start_job(&state, actor, &saved).await;
    let failed = reach(&state, actor, &saved, id, "failed").await;
    assert_eq!(failed["stage"], "audio");
    assert_eq!(failed["audio_ready"], 4, "{failed}");
    assert_eq!(failed["audio_total"], 5);
    assert!(failed["issues"][0]["variant_id"].is_string());
    let old:Vec<Uuid>=sqlx::query_scalar("SELECT asset_id FROM lexicon_next.sentence_audio_asset_references WHERE sentence_id=ANY($1) ORDER BY asset_id")
        .bind([a,b,c]).fetch_all(&pool).await.unwrap();
    assert_eq!(old.len(), 4);
    let before = speech.calls.lock().unwrap().clone();
    assert_eq!(before.len(), 5);
    assert!(
        before.contains(&("en-GB".into(), first.into()))
            && before.contains(&("en-US".into(), first.into()))
    );
    speech.fail_fifth.store(false, Ordering::SeqCst);
    let (code, retry) = task_request(
        &state,
        actor,
        &saved,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        json!({"request_id":Uuid::now_v7(),"base_revision":failed["base_revision"]}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{retry}");
    let ready = reach(&state.clone(), actor, &saved, id, "ready").await;
    assert_eq!(ready["audio_ready"], 5, "{ready}");
    assert_eq!(ready["issues"], json!([]));
    let after = speech.calls.lock().unwrap().clone();
    assert_eq!(after.len(), 6);
    assert_eq!(after[4], after[5]);
    let retained:Vec<Uuid>=sqlx::query_scalar("SELECT asset_id FROM lexicon_next.sentence_audio_asset_references WHERE sentence_id=ANY($1) ORDER BY asset_id")
        .bind([a,b,c]).fetch_all(&pool).await.unwrap();
    assert_eq!(retained.len(), 5);
    assert!(old.iter().all(|asset| retained.contains(asset)));
    assert_eq!(
        full_call(
            &state,
            actor,
            "GET",
            &format!("{path}/publication"),
            Value::Null
        )
        .await
        .1["current"],
        Value::Null
    );

    // An out-of-band deletion cannot be satisfied by replaying the missing object.
    let (lost,lost_key):(Uuid,String)=sqlx::query_as("SELECT a.id,a.object_key FROM lexicon.audio_assets a JOIN lexicon_next.sentence_audio_asset_references r ON r.asset_id=a.id WHERE r.sentence_id=$1")
        .bind(c).fetch_one(&pool).await.unwrap();
    state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap()
        .delete(&ObjectKey::parse(&lost_key).unwrap())
        .await
        .unwrap();
    let retry_command = json!({"request_id":Uuid::now_v7(),"base_revision":ready["base_revision"]});
    let (status, replayed) = task_request(
        &state,
        actor,
        &saved,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        retry_command.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(
        reach(&state, actor, &saved, id, "ready").await["audio_ready"],
        5
    );
    let repaired: Uuid = sqlx::query_scalar(
        "SELECT asset_id FROM lexicon_next.sentence_audio_asset_references WHERE sentence_id=$1",
    )
    .bind(c)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_ne!(repaired, lost);
    assert_eq!(speech.calls.lock().unwrap().len(), 7);

    // An already marked-ready job must no longer look ready after the shared example changes.
    let (status, preview) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        json!({"base_revision":saved["revision"],"base_lifecycle_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let (_, current) = full_call(
        &state,
        actor,
        "GET",
        &format!("/sentences/{c}"),
        Value::Null,
    )
    .await;
    let mut revised = current["draft"]["variants"][0].clone();
    revised["content"]["text"] = json!("We moved to the centre this morning.");
    revised.as_object_mut().unwrap().remove("voice_profile");
    assert_eq!(full_call(&state,actor,"PUT",&format!("/sentences/{c}"),json!({"expected_revision":current["revision"],"target_locale":"en-GB","medium_locale":"zh-Hans","variant":revised})).await.0,StatusCode::OK);
    let (_, latest) = task_request(
        &state,
        actor,
        &saved,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(latest["task"]["status"], "needs_attention");
    let (status, replayed) = task_request(
        &state,
        actor,
        &saved,
        &format!("/assistant-tasks/{id}/retry"),
        "POST",
        retry_command,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed["status"], "needs_attention");
    let command = json!({"request_id":Uuid::now_v7(),"base_revision":preview["revision"],"base_lifecycle_revision":1,"preview_token":preview["preview_token"]});
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publications"),
            command
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    server.abort();
}

#[sqlx::test]
async fn assistant_audio_can_regenerate_a_missing_copy_source_for_an_unvoiced_sentence(
    pool: PgPool,
) {
    let (state, speech, actor, path, entry, server) = setup(&pool).await;
    let text = "The centre opens at nine.";
    let original = example(&state, actor, &variant("en-GB", text), None).await;
    let saved = attach(&state, actor, &path, &entry, &[original]).await;
    let id = start_job(&state, actor, &saved).await;
    reach(&state, actor, &saved, id, "ready").await;
    let key: String = sqlx::query_scalar("SELECT a.object_key FROM lexicon.audio_assets a JOIN lexicon_next.sentence_audio_asset_references r ON r.asset_id=a.id WHERE r.sentence_id=$1")
        .bind(original).fetch_one(&pool).await.unwrap();
    state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap()
        .delete(&ObjectKey::parse(&key).unwrap())
        .await
        .unwrap();
    let unvoiced = example(&state, actor, &variant("en-GB", text), None).await;
    let saved = attach(&state, actor, &path, &saved, &[unvoiced]).await;
    let id = start_job(&state, actor, &saved).await;
    assert_eq!(
        reach(&state, actor, &saved, id, "ready").await["audio_ready"],
        1
    );
    assert_eq!(speech.calls.lock().unwrap().len(), 2);
    server.abort();
}

#[sqlx::test]
async fn assistant_audio_reuses_manual_recording_and_waits_for_human_review(pool: PgPool) {
    let (state, speech, actor, path, entry, server) = setup(&pool).await;
    let id = Uuid::now_v7();
    let key = format!("assets/example/{id}.mp3");
    let space = StorageSpace::parse("audio").unwrap();
    state
        .object_storage
        .get(&space)
        .unwrap()
        .put(
            &ObjectKey::parse(&key).unwrap(),
            b"ID3".to_vec(),
            PutOptions::default(),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,'en-GB','female','fixture.mp3',$3)")
        .bind(id).bind(&key).bind(actor).execute(&pool).await.unwrap();
    let mut v = variant("en-GB", "I doubt they can meet in the centre today.");
    v["audio_assets"] = json!([{"id":id,"locale":"en-GB","gender":"female","content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,"original_name":"fixture.mp3","created_at":"2026-12-09T00:00:00Z"}]);
    let sentence = example(&state, actor, &v, None).await;
    let saved = attach(&state, actor, &path, &entry, &[sentence]).await;
    let task_id = start_job(&state, actor, &saved).await;
    let pending = reach(&state, actor, &saved, task_id, "needs_review").await;
    assert_eq!(pending["audio_ready"], 1);
    assert!(speech.calls.lock().unwrap().is_empty());
    let issue = &pending["issues"][0];
    assert_eq!(issue["field"], "sentence_usage_review");
    // A task saved under an old execution profile must direct editors to the current draft,
    // even when the underlying confirmation still exists.
    let profile: String =
        sqlx::query_scalar("SELECT model FROM lexicon_next.entry_assistant_tasks WHERE id=$1")
            .bind(task_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET model='legacy' WHERE id=$1")
        .bind(task_id)
        .execute(&pool)
        .await
        .unwrap();
    let (status, legacy) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/assistant-tasks/latest"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(legacy["task"]["status"], "needs_attention");
    assert_eq!(
        legacy["task"]["issues"][0]["field"],
        "assistant_configuration_conflict"
    );
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET model=$2 WHERE id=$1")
        .bind(task_id)
        .bind(profile)
        .execute(&pool)
        .await
        .unwrap();
    let confirm = format!(
        "{path}/review-items/{}/confirm",
        issue["review_item_id"].as_str().unwrap()
    );
    // A worker has returned a stale precheck and is about to persist needs_review.
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='running',lease_id=$2,lease_until=clock_timestamp()+interval '30 seconds' WHERE id=$1")
        .bind(task_id).bind(Uuid::now_v7()).execute(&pool).await.unwrap();
    assert_eq!(full_call(&state,actor,"POST",&confirm,json!({"request_id":Uuid::now_v7(),"base_revision":pending["base_revision"],"content_version":issue["content_version"]})).await.0,StatusCode::OK);
    let (queued, lease): (String, Option<Uuid>) = sqlx::query_as(
        "SELECT status,lease_id FROM lexicon_next.entry_assistant_tasks WHERE id=$1",
    )
    .bind(task_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((queued.as_str(), lease), ("queued", None));
    let ready = reach(&state, actor, &saved, task_id, "ready").await;
    assert_eq!(ready["audio_ready"], 1);
    assert!(speech.calls.lock().unwrap().is_empty());
    server.abort();
}

#[sqlx::test]
async fn assistant_audio_reuses_existing_voice_identity_when_inheritance_selects_same_alias(
    pool: PgPool,
) {
    let (state, speech, actor, path, entry, server) = setup(&pool).await;
    let previous = Uuid::now_v7();
    let recommended = Uuid::now_v7();
    let alias = "en-gb-sonianeural";
    let groups = json!([{"id":Uuid::now_v7(),"name":"示例","areas":["example"],"revision":1,"is_global":false,
        "uk":[{"id":recommended,"name":"自然朗读","voice_alias":alias,"selected":true,"parameters":{"rate_percent":0,"pitch_semitones":0,"style":null}}],"us":[]}]);
    sqlx::query("UPDATE speech.dubbing_groups SET groups=$1 WHERE singleton")
        .bind(groups)
        .execute(&pool)
        .await
        .unwrap();
    let mut input = variant("en-GB", "They studied in the centre this morning.");
    input["voice_profile"] = json!({"dubbing":{"area":"example","uk":{"mode":"inherit"},"us":{"mode":"inherit"}},
        "voices":[{"version_id":previous,"version_name":"原有声音","voice_id":alias,"locale":"en-GB","rate_percent":0,"enabled":true}]});
    let sentence = example(&state, actor, &input, None).await;
    let saved = attach(&state, actor, &path, &entry, &[sentence]).await;
    let job = start_job(&state, actor, &saved).await;
    assert_eq!(
        reach(&state, actor, &saved, job, "ready").await["audio_ready"],
        1
    );
    let (_, current) = full_call(
        &state,
        actor,
        "GET",
        &format!("/sentences/{sentence}"),
        Value::Null,
    )
    .await;
    let profiles = current["draft"]["variants"][0]["voice_profile"]["voices"]
        .as_array()
        .unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0]["version_id"], json!(previous));
    assert!(profiles[0]["audio_asset_id"].is_string());
    assert_eq!(speech.calls.lock().unwrap().len(), 1);
    server.abort();
}

#[sqlx::test]
async fn assistant_audio_recovers_a_ready_receipt_after_losing_the_job_lease(pool: PgPool) {
    let (state, speech, actor, path, entry, server) = setup(&pool).await;
    speech.hold.store(true, Ordering::SeqCst);
    let sentence = example(
        &state,
        actor,
        &variant("en-GB", "They stopped at the centre."),
        None,
    )
    .await;
    let saved = attach(&state, actor, &path, &entry, &[sentence]).await;
    let job = start_job(&state, actor, &saved).await;
    for _ in 0..3 {
        due(&pool, job).await;
        assert!(run_once(&state).await.unwrap());
    }
    let worker = tokio::spawn({
        let state = state.clone();
        async move { run_once(&state).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(5), speech.entered.notified())
        .await
        .unwrap();
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(job).execute(&pool).await.unwrap();
    speech.resume.notify_one();
    assert!(worker.await.unwrap());
    let asset:Uuid=sqlx::query_scalar("SELECT asset_id FROM lexicon.audio_generations WHERE created_by_admin_id=$1 AND state='ready'").bind(actor).fetch_one(&pool).await.unwrap();
    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon_next.sentence_audio_asset_references WHERE sentence_id=$1",
    )
    .bind(sentence)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before, 0, "an expired worker cannot attach");
    speech.hold.store(false, Ordering::SeqCst);
    let ready = reach(&state.clone(), actor, &saved, job, "ready").await;
    assert_eq!(ready["audio_ready"], 1);
    let bound: Uuid = sqlx::query_scalar(
        "SELECT asset_id FROM lexicon_next.sentence_audio_asset_references WHERE sentence_id=$1",
    )
    .bind(sentence)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(asset, bound);
    assert_eq!(
        speech.calls.lock().unwrap().len(),
        1,
        "a completed receipt must be reused"
    );
    server.abort();
}

#[sqlx::test]
async fn assistant_audio_does_not_bind_a_slow_result_after_original_changes(pool: PgPool) {
    let (state, speech, actor, path, entry, server) = setup(&pool).await;
    speech.hold.store(true, Ordering::SeqCst);
    let mut v = variant("en-GB", "They stopped at the centre.");
    let sentence = example(&state, actor, &v, None).await;
    let saved = attach(&state, actor, &path, &entry, &[sentence]).await;
    let job = start_job(&state, actor, &saved).await;
    for _ in 0..3 {
        due(&pool, job).await;
        assert!(run_once(&state).await.unwrap());
    }
    let worker = tokio::spawn({
        let state = state.clone();
        async move { run_once(&state).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(5), speech.entered.notified())
        .await
        .unwrap();
    v["content"]["text"] = json!("They walked to the centre after class.");
    assert_eq!(full_call(&state,actor,"PUT",&format!("/sentences/{sentence}"),json!({"expected_revision":1,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":v})).await.0,StatusCode::OK);
    speech.resume.notify_one();
    assert!(worker.await.unwrap());
    let (_, task) = task_request(
        &state,
        actor,
        &saved,
        "/assistant-tasks/latest",
        "GET",
        Value::Null,
    )
    .await;
    assert_eq!(task["task"]["status"], "conflict");
    let bound: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon_next.sentence_audio_asset_references WHERE sentence_id=$1",
    )
    .bind(sentence)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bound, 0);
    server.abort();
}

mod inventory {
    use super::*;
    use tsz_rust::platform::storage::{
        ObjectMetadata, ObjectStore, PresignedRequest, StorageError,
    };

    struct Observed {
        store: Arc<dyn ObjectStore>,
        stats: Mutex<Vec<ObjectKey>>,
    }

    #[async_trait::async_trait]
    impl ObjectStore for Observed {
        fn space(&self) -> &StorageSpace {
            self.store.space()
        }
        fn policy(&self) -> &StoragePolicy {
            self.store.policy()
        }
        async fn put(
            &self,
            key: &ObjectKey,
            body: Vec<u8>,
            options: PutOptions,
        ) -> Result<ObjectMetadata, StorageError> {
            self.store.put(key, body, options).await
        }
        async fn stat(&self, key: &ObjectKey) -> Result<ObjectMetadata, StorageError> {
            self.stats.lock().unwrap().push(key.clone());
            self.store.stat(key).await
        }
        async fn read(&self, key: &ObjectKey) -> Result<Vec<u8>, StorageError> {
            self.store.read(key).await
        }
        async fn presign_read(&self, key: &ObjectKey) -> Result<PresignedRequest, StorageError> {
            self.store.presign_read(key).await
        }
        async fn presign_write(
            &self,
            key: &ObjectKey,
            len: u64,
            options: PutOptions,
        ) -> Result<PresignedRequest, StorageError> {
            self.store.presign_write(key, len, options).await
        }
        async fn copy(
            &self,
            src: &ObjectKey,
            dest: &ObjectKey,
        ) -> Result<ObjectMetadata, StorageError> {
            self.store.copy(src, dest).await
        }
        async fn delete(&self, key: &ObjectKey) -> Result<(), StorageError> {
            self.store.delete(key).await
        }
    }

    #[sqlx::test]
    async fn assistant_inventory_bounds_metadata_reads_and_rechecks_before_completion(
        pool: PgPool,
    ) {
        let (mut state, speech, actor, path, entry, server) = setup(&pool).await;
        let store = Arc::new(Observed {
            store: state
                .object_storage
                .get(&StorageSpace::parse("audio").unwrap())
                .unwrap(),
            stats: Mutex::default(),
        });
        state.object_storage =
            StorageRegistry::from_stores([store.clone() as Arc<dyn ObjectStore>]).unwrap();
        let mut ids = vec![];
        for n in 0..20 {
            ids.push(
                example(
                    &state,
                    actor,
                    &variant("en-GB", &format!("We met at the centre on day {n}.")),
                    None,
                )
                .await,
            );
        }
        let saved = attach(&state, actor, &path, &entry, &ids).await;
        let task = start_job(&state, actor, &saved).await;
        let stage = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT stage FROM lexicon_next.entry_assistant_tasks WHERE id=$1",
            )
            .bind(task)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        for _ in 0..4 {
            if stage().await == "audio" {
                break;
            }
            due(&pool, task).await;
            assert!(run_once(&state).await.unwrap());
        }
        assert_eq!(stage().await, "audio");
        for _ in 0..ids.len() {
            due(&pool, task).await;
            assert!(run_once(&state).await.unwrap());
        }
        assert_eq!(speech.calls.lock().unwrap().len(), ids.len());
        let before = store.stats.lock().unwrap().len();
        assert!(
            before <= ids.len(),
            "repeated metadata probes before final pass: {before}"
        );
        // Lose an already inspected object after the final generation. The
        // assistant must repair it before moving on to publication checks.
        let lost = store.stats.lock().unwrap()[0].clone();
        store.delete(&lost).await.unwrap();
        due(&pool, task).await;
        assert!(run_once(&state).await.unwrap());
        assert_eq!(stage().await, "audio");
        assert_eq!(speech.calls.lock().unwrap().len(), ids.len() + 1);
        due(&pool, task).await;
        assert!(run_once(&state).await.unwrap());
        assert_eq!(stage().await, "publication_check");
        assert!(store.stats.lock().unwrap().len() <= 3 * ids.len() + 1);
        server.abort();
    }
}
