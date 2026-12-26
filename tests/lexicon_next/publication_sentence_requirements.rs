use super::*;

#[path = "publication_review.rs"]
mod semantic_review;
use std::{sync::Arc, time::Duration};
use tsz_rust::platform::storage::{
    MemoryAdapter, ObjectKey, ObjectStore, PutOptions, StoragePolicy, StoragePrivacy,
    StorageRegistry, StorageSpace,
};

fn with_storage(pool: &PgPool) -> (AppState, Arc<dyn ObjectStore>) {
    let storage = MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(StoragePrivacy::Private, 1024, Duration::from_secs(60), None).unwrap(),
    );
    let mut state = AppState::for_test(pool.clone());
    state.object_storage = StorageRegistry::from_stores([storage.clone()]).unwrap();
    (state, storage)
}

#[sqlx::test]
async fn vanished_recording_blocks_fresh_precheck_and_an_already_checked_publish(pool: PgPool) {
    let actor = publisher(&pool).await;
    let (state, storage) = with_storage(&pool);
    let state = strict(state);
    let (path, saved) = fixture(&state, &pool, actor).await;
    let upload = recording(&state, &pool, actor, "en-GB").await;
    let key = ObjectKey::parse(format!("audio/{}.mp3", upload["id"].as_str().unwrap())).unwrap();
    let example = variant(
        "en-GB",
        "Meet me here.",
        vec![translation("在这儿见。")],
        vec![upload],
    );
    let sentence = add_example(&state, actor, &example).await;
    let mut draft = saved["draft"].clone();
    draft["senses"][0]["sentence_ids"] = json!([sentence]);
    let (status, updated) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let checked_with_audio = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(
        checked_with_audio["can_publish"], true,
        "{checked_with_audio}"
    );
    storage.delete(&key).await.unwrap();
    let (status, problem) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&checked_with_audio),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    has_issue(
        &checked(&state, actor, &path, 3, 1).await,
        &example["id"],
        "audio_assets",
    );
}

const SENTENCE_GRANTS: &[&str] = &[
    "sentences.access",
    "sentences.create",
    "sentences.edit",
    "sentences.publish",
];

async fn publisher(pool: &PgPool) -> Uuid {
    let mut grants = PUBLISH.to_vec();
    grants.extend(SENTENCE_GRANTS);
    admin(pool, &grants).await
}

fn strict(mut state: AppState) -> AppState {
    state.lexicon_next_sentence_publication_required = true;
    state
}

fn has_issue(preview: &Value, id: &Value, field: &str) {
    assert_eq!(preview["can_publish"], false, "{preview}");
    assert!(
        preview["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["node_id"] == *id && row["field"] == field }),
        "{preview}"
    );
}

#[sqlx::test]
async fn historical_snapshot_survives_while_missing_sense_example_blocks_republication(
    pool: PgPool,
) {
    let (legacy, _) = with_storage(&pool);
    let actor = publisher(&pool).await;
    let (path, saved) = fixture(&legacy, &pool, actor).await;
    let preview = checked(&legacy, actor, &path, 2, 1).await;
    let (status, published) = full_call(
        &legacy,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");

    let example = variant(
        "en-GB",
        "Meet me at the centre.",
        vec![translation("在中心见。")],
        vec![recording(&legacy, &pool, actor, "en-GB").await],
    );
    let sentence = add_example(&legacy, actor, &example).await;
    let mut draft = saved["draft"].clone();
    let mut missing = draft["senses"][0].clone();
    missing["id"] = json!(Uuid::now_v7());
    for field in ["definitions", "equivalents"] {
        for item in missing[field].as_array_mut().unwrap() {
            item["id"] = json!(Uuid::now_v7());
        }
    }
    missing["definitions"][0]["text"] = json!("A place for an activity.");
    draft["senses"][0]["sentence_ids"] = json!([sentence]);
    draft["senses"]
        .as_array_mut()
        .unwrap()
        .push(missing.clone());
    let (status, current) = full_call(
        &legacy,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    let old_preview = checked(&legacy, actor, &path, 3, 2).await;
    assert_eq!(old_preview["can_publish"], true, "{old_preview}");

    let state = strict(legacy);
    let preview = checked(&state, actor, &path, 3, 2).await;
    has_issue(&preview, &missing["id"], "sentence_ids");
    assert_eq!(preview["issues"].as_array().unwrap().len(), 1, "{preview}");
    let (status, problem) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&old_preview),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    let (status, problem) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    let (_, history) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(history["current"], published);
}

pub(super) async fn recording(state: &AppState, pool: &PgPool, actor: Uuid, locale: &str) -> Value {
    let id = Uuid::now_v7();
    let key = format!("audio/{id}.mp3");
    let storage = state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap();
    storage
        .put(
            &ObjectKey::parse(&key).unwrap(),
            vec![1, 2, 3],
            PutOptions::default(),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,$3,'female','fixture.mp3',$4)")
        .bind(id).bind(key).bind(locale).bind(actor).execute(pool).await.unwrap();
    json!({"id":id,"locale":locale,"gender":"female","content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,"original_name":"fixture.mp3","created_at":"2026-12-08T00:00:00Z"})
}

fn translation(text: &str) -> Value {
    json!({"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency","content":{"version":2,"text":text,"annotations":[]}})
}

fn variant(locale: &str, text: &str, translations: Vec<Value>, recordings: Vec<Value>) -> Value {
    json!({"id":Uuid::now_v7(),"locale":locale,"level":"A1","content":{"version":2,"text":text,"annotations":[]},"translations":translations,"audio_assets":recordings})
}

async fn edit_example(
    state: &AppState,
    actor: Uuid,
    sentence: Uuid,
    revision: i64,
    variant: &Value,
) {
    let (status, result) = full_call(state, actor, "PUT", &format!("/sentences/{sentence}"), json!({"expected_revision":revision,"target_locale":variant["locale"],"medium_locale":"zh-Hans","variant":variant})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
}

async fn add_example(state: &AppState, actor: Uuid, variant: &Value) -> Uuid {
    let sentence = Uuid::now_v7();
    let (status, result) = full_call(state, actor, "POST", "/sentences", json!({"id":sentence,"target_language":"en","target_locale":variant["locale"],"medium_locale":"zh-Hans","variant":variant})).await;
    assert_eq!(status, StatusCode::CREATED, "{result}");
    sentence
}

#[sqlx::test]
async fn actual_example_versions_require_translations_and_current_recordings(pool: PgPool) {
    let actor = publisher(&pool).await;
    let state = strict(with_storage(&pool).0);
    let (path, saved) = fixture(&state, &pool, actor).await;
    let british = variant(
        "en-GB",
        "Meet me here.",
        vec![translation("在这儿见。")],
        vec![recording(&state, &pool, actor, "en-GB").await],
    );
    let single = add_example(&state, actor, &british).await;
    let other_british = variant(
        "en-GB",
        "Meet me near the park.",
        vec![translation("在公园旁见。")],
        vec![recording(&state, &pool, actor, "en-GB").await],
    );
    let bilingual = add_example(&state, actor, &other_british).await;
    let mut american = variant("en-US", "Meet me near the park.", vec![], vec![]);
    edit_example(&state, actor, bilingual, 1, &american).await;
    let mut draft = saved["draft"].clone();
    draft["senses"][0]["sentence_ids"] = json!([single, bilingual]);
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let preview = checked(&state, actor, &path, 3, 1).await;
    has_issue(&preview, &american["id"], "translations");
    has_issue(&preview, &american["id"], "audio_assets");
    assert_eq!(preview["issues"].as_array().unwrap().len(), 2, "{preview}");

    american["translations"] = json!([translation("在公园旁见。")]);
    let mut original_recording = recording(&state, &pool, actor, "en-US").await;
    original_recording["is_default"] = json!(true);
    american["audio_assets"] = json!([original_recording]);
    edit_example(&state, actor, bilingual, 2, &american).await;
    let ready = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(ready["can_publish"], true, "{ready}");

    american["translations"][0]["content"]["text"] = json!("到公园旁碰面。");
    edit_example(&state, actor, bilingual, 3, &american).await;
    let latest = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(latest["can_publish"], true, "{latest}");
    assert_ne!(latest["preview_token"], ready["preview_token"]);
    let (status, problem) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&ready),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    american["content"]["text"] = json!("Meet me near the school.");
    edit_example(&state, actor, bilingual, 4, &american).await;
    let stale = checked(&state, actor, &path, 3, 1).await;
    has_issue(&stale, &american["id"], "audio_assets");
    assert_eq!(stale["issues"].as_array().unwrap().len(), 1, "{stale}");

    let replacement = recording(&state, &pool, actor, "en-US").await;
    let old_id = american["audio_assets"][0]["id"].clone();
    american["audio_assets"]
        .as_array_mut()
        .unwrap()
        .push(replacement.clone());
    edit_example(&state, actor, bilingual, 5, &american).await;
    let repaired = checked(&state, actor, &path, 3, 1).await;
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&repaired),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let frozen = published["snapshot"]["sentence_resources"]
        .as_array()
        .unwrap();
    assert_eq!(frozen.len(), 2);
    let us = frozen
        .iter()
        .flat_map(|example| example["draft"]["variants"].as_array().unwrap())
        .find(|row| row["locale"] == "en-US")
        .unwrap();
    assert_eq!(us["audio_assets"].as_array().unwrap().len(), 1, "{us}");
    assert_eq!(us["audio_assets"][0]["id"], replacement["id"]);
    let (_, current_draft) = full_call(
        &state,
        actor,
        "GET",
        &format!("/sentences/{bilingual}"),
        Value::Null,
    )
    .await;
    let current_us = current_draft["draft"]["variants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["locale"] == "en-US")
        .unwrap();
    assert_eq!(current_us["audio_assets"][0]["id"], old_id);
}

#[sqlx::test]
async fn generated_audio_must_be_ready_enabled_and_match_the_example(pool: PgPool) {
    let actor = publisher(&pool).await;
    let state = strict(with_storage(&pool).0);
    let (path, saved) = fixture(&state, &pool, actor).await;
    let mut example = variant(
        "en-GB",
        "Meet me here.",
        vec![translation("在这儿见。")],
        vec![],
    );
    let asset = recording(&state, &pool, actor, "en-GB").await;
    let asset_id: Uuid = serde_json::from_value(asset["id"].clone()).unwrap();
    let version = Uuid::now_v7();
    let rich = example["content"].clone();
    // A stored formal receipt, not a call to a model or audio provider.
    sqlx::query("INSERT INTO lexicon.audio_generations(asset_id,request_id,created_by_admin_id,input_hash,source,voice,resolved_content,state) VALUES($1,$2,$3,$4,$5,$6,$7,'ready')")
        .bind(asset_id).bind(Uuid::now_v7()).bind(actor).bind(vec![0u8;32])
        .bind(json!({"kind":"text","content":rich,"form_links":[]}))
        .bind(json!({"version_id":version,"voice_id":"saved-voice","locale":"en-GB","rate_percent":0,"pitch_semitones":0,"volume_percent":100,"style":""}))
        .bind(&rich).execute(&pool).await.unwrap();
    example["voice_profile"] = json!({"voices":[{
        "version_id":version,"version_name":"verified fixture","voice_id":"saved-voice",
        "locale":"en-GB","enabled":true,"rate_percent":0,"audio_asset_id":asset_id
    }]});
    let sentence = add_example(&state, actor, &example).await;
    let mut draft = saved["draft"].clone();
    draft["senses"][0]["sentence_ids"] = json!([sentence]);
    let (status, updated) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let ready = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(ready["can_publish"], true, "{ready}");

    // Make the stored receipt stale without using the draft API, which itself
    // refuses to save a stale synthesis binding.
    sqlx::query(
        "UPDATE lexicon.audio_generations SET resolved_content='{}'::jsonb WHERE asset_id=$1",
    )
    .bind(asset_id)
    .execute(&pool)
    .await
    .unwrap();
    let stale = checked(&state, actor, &path, 3, 1).await;
    has_issue(&stale, &example["id"], "audio_assets");
    let (status, response) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&ready),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");

    sqlx::query("UPDATE lexicon.audio_generations SET resolved_content=$2 WHERE asset_id=$1")
        .bind(asset_id)
        .bind(&rich)
        .execute(&pool)
        .await
        .unwrap();
    example["voice_profile"]["voices"][0]["enabled"] = json!(false);
    edit_example(&state, actor, sentence, 1, &example).await;
    has_issue(
        &checked(&state, actor, &path, 3, 1).await,
        &example["id"],
        "audio_assets",
    );
}

#[sqlx::test]
async fn origin_migration_does_not_promote_unverified_historical_uploads(pool: PgPool) {
    let state = strict(with_storage(&pool).0);
    let actor = publisher(&pool).await;
    let (path, saved) = fixture(&state, &pool, actor).await;
    let mut example = variant(
        "en-GB",
        "Meet me here.",
        vec![translation("在这儿见。")],
        vec![recording(&state, &pool, actor, "en-GB").await],
    );
    let sentence = add_example(&state, actor, &example).await;
    let mut draft = saved["draft"].clone();
    draft["senses"][0]["sentence_ids"] = json!([sentence]);
    let (status, updated) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let confirmed = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(confirmed["can_publish"], true, "{confirmed}");
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&confirmed),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let mut without_recording = example.clone();
    without_recording["audio_assets"] = json!([]);
    edit_example(&state, actor, sentence, 1, &without_recording).await;

    sqlx::raw_sql(include_str!(
        "../../migrations/20261208120000_next_sentence_recording_origins.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261208120000_next_sentence_recording_origins.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    example["content"]["text"] = json!("Meet me over there.");
    example["translations"][0]["content"]["text"] = json!("到那边集合。");
    edit_example(&state, actor, sentence, 2, &example).await;
    has_issue(
        &checked(&state, actor, &path, 3, 2).await,
        &example["id"],
        "audio_assets",
    );
}

#[path = "dictation_batch.rs"]
mod dictation_batch;
