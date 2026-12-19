use super::*;
use std::time::Duration;
use tsz_rust::platform::storage::{
    MemoryAdapter, ObjectContentType, ObjectKey, PutOptions, StoragePolicy, StoragePrivacy,
    StorageRegistry, StorageSpace,
};

async fn request(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    url: &str,
    body: Value,
) -> (u16, Value) {
    send_caps(
        state,
        auth,
        method,
        url,
        body,
        &format!("{LEGACY},skill-practice-v1,skill-text-v1,dictation-v1"),
    )
    .await
}
async fn ok(state: &AppState, auth: &AuthUser, method: &str, url: &str, body: Value) -> Value {
    let (status, data) = request(state, auth, method, url, body).await;
    assert_eq!(status, 200, "{method} {url} {data}");
    data
}

async fn attach_sentence(pool: &PgPool, state: &mut AppState, list: Uuid) -> Uuid {
    let store = MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(StoragePrivacy::Private, 1024, Duration::from_secs(60), None).unwrap(),
    );
    let asset = Uuid::now_v7();
    let key = format!("fixtures/learning/{asset}.mp3");
    store
        .put(
            &ObjectKey::parse(&key).unwrap(),
            b"ID3".to_vec(),
            PutOptions::new(Some(ObjectContentType::parse("audio/mpeg").unwrap())),
        )
        .await
        .unwrap();
    state.object_storage = StorageRegistry::from_stores([store]).unwrap();
    let entry = list_entry(pool, list).await;
    let (mut raw,actor):(Value,Uuid)=sqlx::query_as("SELECT snapshot,published_by_admin_id FROM lexicon_next.publications WHERE entry_id=$1 ORDER BY lifecycle_revision DESC LIMIT 1").bind(entry).fetch_one(pool).await.unwrap();
    let sentence = Uuid::now_v7();
    let content = json!({"version":2,"text":"I ate an apple.","annotations":[]});
    raw["draft"]["senses"][0]["sentence_ids"] = json!([sentence]);
    raw["sentence_resources"] = json!([{
      "id":sentence,"target_language":"en","owner_id":actor,"revision":1,"updated_at":chrono::Utc::now(),"reference_count":1,
      "draft":{"schema_version":1,"variants":[{"id":Uuid::now_v7(),"locale":"en-GB","level":"A1","content":content,"translations":[],
        "voice_profile":{"voices":[{"locale":"en-GB","enabled":true,"voice_id":"sonia","rate_percent":0,"audio_asset_id":asset}]}
      }]}
    }]);
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,'en-GB','female','fixture.mp3',$3)")
 .bind(asset).bind(&key).bind(actor).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO speech.voices(id,alias,provider,provider_voice_id,locale,accent,gender,styles,provider_version) VALUES($1,'sonia','azure','en-GB-SoniaNeural','en-GB','gb','female','[]','v1') ON CONFLICT(alias) DO UPDATE SET enabled=true")
 .bind(Uuid::now_v7()).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO lexicon.audio_generations(asset_id,request_id,created_by_admin_id,input_hash,source,voice,resolved_content,state) VALUES($1,$2,$3,$4,$5,'{}',$6,'ready')")
 .bind(asset).bind(Uuid::now_v7()).bind(actor).bind(vec![0u8;32]).bind(json!({"kind":"text","content":content,"form_links":[]})).bind(&content).execute(pool).await.unwrap();
    register_sentence(pool, entry, actor, raw, asset).await;
    asset
}

async fn register_sentence(pool: &PgPool, entry: Uuid, actor: Uuid, raw: Value, asset: Uuid) {
    let publication = Uuid::now_v7();
    let sense = Uuid::parse_str(raw["draft"]["senses"][0]["id"].as_str().unwrap()).unwrap();
    let sentence = Uuid::parse_str(raw["sentence_resources"][0]["id"].as_str().unwrap()).unwrap();
    let (revision,lifecycle):(i64,i64)=sqlx::query_as("UPDATE lexicon_next.entries SET revision=revision+1,lifecycle_revision=lifecycle_revision+1 WHERE id=$1 RETURNING revision,lifecycle_revision").bind(entry).fetch_one(pool).await.unwrap();
    sqlx::query("INSERT INTO lexicon_next.draft_revisions(entry_id,revision,actor_id,document) VALUES($1,$2,$3,$4)").bind(entry).bind(revision).bind(actor).bind(&raw["draft"]).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO lexicon_next.publications(id,entry_id,revision,lifecycle_revision,published_by_admin_id,snapshot) VALUES($1,$2,$3,$4,$5,$6)").bind(publication).bind(entry).bind(revision).bind(lifecycle).bind(actor).bind(raw).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO lexicon_next.publication_audio_references(publication_id,asset_id,resource_id) VALUES($1,$2,$3)").bind(publication).bind(asset).bind(sentence).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO learning_dictation_materials(publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,asset_id) VALUES($1,$2,$3,'uk','A1','I ate an apple.','apple',$4)").bind(publication).bind(sense).bind(sentence).bind(asset).execute(pool).await.unwrap();
    tsz_rust::lexicon_next::backfill_learning_publications(pool)
        .await
        .unwrap();
}

#[sqlx::test]
async fn dictation_rejects_competing_recordings(pool: PgPool) {
    let (mut state, _, list) = fixture(&pool, 1).await;
    let asset = attach_sentence(&pool, &mut state, list).await;
    let other = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id)
        SELECT $1,$2,$2,content_type,size_bytes,locale,gender,original_name,created_by_admin_id FROM lexicon.audio_assets WHERE id=$3")
        .bind(other).bind(format!("fixtures/learning/{other}.mp3")).bind(asset).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO lexicon_next.publication_audio_references(publication_id,asset_id,resource_id)
        SELECT publication_id,$1,sentence_id FROM learning_dictation_materials WHERE asset_id=$2",
    )
    .bind(other)
    .bind(asset)
    .execute(&pool)
    .await
    .unwrap();
    let inserted = sqlx::query("INSERT INTO learning_dictation_materials(publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,asset_id)
        SELECT publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,$1 FROM learning_dictation_materials WHERE asset_id=$2 ON CONFLICT DO NOTHING")
        .bind(other).bind(asset).execute(&pool).await.unwrap();
    assert_eq!(inserted.rows_affected(), 0);
    let active: Vec<Uuid> =
        sqlx::query_scalar("SELECT asset_id FROM learning_dictation_materials WHERE enabled")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(active, vec![asset]);
}

#[sqlx::test]
async fn dictation_refresh_rebinds_republished_sentence(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let (mut state, a, list) = fixture(&pool, 1).await;
    state.learning_skills_enabled = true;
    let asset = attach_sentence(&pool, &mut state, list).await;
    let s = &state;
    let mut b = preview_body(list, None);
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"plan","question_types":["dictation"]});
    let p = ok(s, &a, "POST", &format!("{PLANS}/preview"), b.clone()).await;
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    b["name"] = json!("听写");
    b["idempotency_key"] = json!(Uuid::now_v7());
    let plan = ok(s, &a, "POST", PLANS, b).await;
    let path = format!("{PLANS}/{}", plan["task"]["id"].as_str().unwrap());
    let (entry,actor,raw):(Uuid,Uuid,Value)=sqlx::query_as("SELECT p.entry_id,p.published_by_admin_id,p.snapshot FROM lexicon_next.publications p JOIN learning_dictation_materials m ON m.publication_id=p.id WHERE m.asset_id=$1").bind(asset).fetch_one(&pool).await.unwrap();
    sqlx::query("UPDATE learning_dictation_materials SET enabled=false WHERE asset_id=$1")
        .bind(asset)
        .execute(&pool)
        .await
        .unwrap();
    register_sentence(&pool, entry, actor, raw, asset).await;
    let detail = ok(s, &a, "GET", &path, Value::Null).await;
    let mut input = json!({"after_cycle_id":detail["current_cycle"]["id"],"expected_revision":detail["task"]["revision"],"operation":"refresh_sources"});
    let preview = ok(
        s,
        &a,
        "POST",
        &format!("{path}/cycles/preview"),
        input.clone(),
    )
    .await;
    input["preview_fingerprint"] = preview["preview"]["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    ok(s, &a, "POST", &format!("{path}/cycles"), input).await;
    let run = ok(s, &a, "POST", &format!("{path}/runs"), start_body(None)).await;
    let url = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let page = ok(s, &a, "GET", &url, Value::Null).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let question = Uuid::parse_str(page["items"][0]["id"].as_str().unwrap()).unwrap();
    let snapshot: Value = sqlx::query_scalar(
        "SELECT answer_snapshot->'dictation' FROM learning_questions WHERE id=$1",
    )
    .bind(question)
    .fetch_one(&pool)
    .await
    .unwrap();
    let current: Uuid = sqlx::query_scalar(
        "SELECT id FROM learning_dictation_materials WHERE enabled AND asset_id=$1",
    )
    .bind(asset)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(snapshot["material_id"], json!(current));
    assert_eq!(snapshot["asset_id"], json!(asset));
}

#[sqlx::test]
async fn dictation_requires_exact_audio_and_preserves_first_answer(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let (mut state, a, list) = fixture(&pool, 1).await;
    state.learning_skills_enabled = true;
    let asset = attach_sentence(&pool, &mut state, list).await;
    let s = &state;
    let mut b = preview_body(list, None);
    b["practice_mode"] = json!("skill_v1");
    b["skill_config"] = json!({"entry":"plan","question_types":["dictation"]});
    let preview = format!("{PLANS}/preview");
    // The source has a recording, but cannot bypass the profile or the approved target.
    for (level, answer) in [("A2", "apple"), ("A1", "ate")] {
        sqlx::query(
            "UPDATE learning_dictation_materials SET min_level=$1, answer=$2 WHERE asset_id=$3",
        )
        .bind(level)
        .bind(answer)
        .bind(asset)
        .execute(&pool)
        .await
        .unwrap();
        let p = ok(s, &a, "POST", &preview, b.clone()).await;
        assert_eq!(p["skill_preview"]["main_count"], 0, "{p}");
    }
    sqlx::query("UPDATE learning_dictation_materials SET answer='apple' WHERE asset_id=$1")
        .bind(asset)
        .execute(&pool)
        .await
        .unwrap();
    let p = ok(s, &a, "POST", &preview, b.clone()).await;
    assert_eq!(p["skill_preview"]["main_count"], 1, "{p}");
    b["preview_fingerprint"] = p["preview_fingerprint"].clone();
    b["name"] = json!("听写");
    b["idempotency_key"] = json!(Uuid::now_v7());
    let plan = ok(s, &a, "POST", PLANS, b).await;
    let id = plan["task"]["id"].as_str().unwrap();
    let run = ok(
        s,
        &a,
        "POST",
        &format!("{PLANS}/{id}/runs"),
        start_body(None),
    )
    .await;
    let url = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    assert_eq!(send(s, &a, "GET", &url, Value::Null, true).await.0, 409);
    let questions = format!("{url}/questions");
    let page = ok(s, &a, "GET", &questions, Value::Null).await;
    let q = &page["items"][0];
    assert_eq!(q["skill_kind"], "dictation");
    assert_eq!(q["prompt"]["definition"], "I ate an ____.");
    assert!(!q.to_string().contains("apple"));
    let audio = format!("{questions}/{}/audio", q["id"].as_str().unwrap());
    let first = answer_body(q, "wrong");
    assert_eq!(
        request(s, &a, "POST", &answer_path(&run), first.clone())
            .await
            .0,
        409
    );
    assert_eq!(
        request(s, &a, "GET", &format!("{audio}?accent=us"), Value::Null)
            .await
            .0,
        404
    );
    for _ in 0..2 {
        let played = ok(s, &a, "GET", &format!("{audio}?accent=uk"), Value::Null).await;
        assert_eq!(played["audio"]["asset_id"], json!(asset));
        assert!(played["phonetic"].is_null());
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_question_spelling_hints")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let receipt = ok(s, &a, "POST", &answer_path(&run), first.clone()).await;
    assert_eq!(receipt["is_correct"], false, "{receipt}");
    assert_eq!(
        ok(s, &a, "POST", &answer_path(&run), first).await["answer_id"],
        receipt["answer_id"]
    );
    let read = ok(s, &a, "GET", &questions, Value::Null).await;
    assert_eq!(
        read["items"][0]["feedback"]["full_structure"],
        "I ate an apple."
    );
    sqlx::query("UPDATE plan_clock.instant SET at=at+interval '10 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let remedy = ok(
        s,
        &a,
        "POST",
        &format!("{url}/remedies/next"),
        json!({"idempotency_key":Uuid::now_v7()}),
    )
    .await;
    assert_eq!(remedy["question"]["id"], q["id"], "{remedy}");
    let submit = format!(
        "{url}/remedies/{}/answers",
        remedy["remedy_id"].as_str().unwrap()
    );
    let corrected = ok(
        s,
        &a,
        "POST",
        &submit,
        json!({"idempotency_key":Uuid::now_v7(),"answer":"Apple"}),
    )
    .await;
    assert_eq!(corrected["is_correct"], true);
    let done = ok(s, &a, "GET", &url, Value::Null).await;
    assert_eq!(done["skill_progress"]["first_correct"], 0);
    assert_eq!(done["skill_progress"]["corrected_count"], 1);
    sqlx::query("UPDATE speech.voices SET enabled=false WHERE alias='sonia'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        request(s, &a, "GET", &format!("{audio}?accent=uk"), Value::Null)
            .await
            .0,
        404
    );
}

#[sqlx::test]
async fn class_v2_dictation_requires_authorized_audio_for_each_question(pool: PgPool) {
    use crate::wordlists_support::classroom::{assignment_v2, versioned};
    let (mut state, learner, list) = fixture(&pool, 1).await;
    let asset = attach_sentence(&pool, &mut state, list).await;
    sqlx::query("UPDATE wordlists SET state='published' WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    state.learning_skills_enabled = true;
    let (_, work) = assignment_v2(
        &state,
        &learner,
        &[json!(list)],
        &["dictation"],
        json!({"dictation":1}),
    )
    .await;
    let (status, turn) = versioned(
        &state,
        &learner,
        "GET",
        &format!("{work}/next"),
        Value::Null,
        "v2",
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    let q = &turn["question"];
    assert_eq!(q["question_type"], "dictation", "{turn}");
    assert_eq!(q["definition"], "I ate an ____.");
    assert!(!q.to_string().contains("apple"));
    let id = q["id"].as_str().unwrap();
    let audio = format!("{work}/questions/{id}/dictation/audio");
    let path = format!("{work}/answers");
    let answer = json!({"question_id":id,"answer":"pear","idempotency_key":Uuid::now_v7()});
    assert_eq!(
        versioned(&state, &learner, "POST", &path, answer.clone(), "v2")
            .await
            .0,
        409
    );
    for _ in 0..2 {
        let (status, clip) = versioned(&state, &learner, "GET", &audio, Value::Null, "v2").await;
        assert_eq!(status, 200, "{clip}");
        assert_eq!(clip["audio"]["asset_id"], json!(asset));
    }
    let (status, receipt) = versioned(&state, &learner, "POST", &path, answer, "v2").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["correct"], false);
    assert_eq!(receipt["answer"], "apple");
    assert_eq!(
        versioned(&state, &learner, "GET", &audio, Value::Null, "v2")
            .await
            .0,
        409
    );
    sqlx::query("UPDATE class_answers SET accepted_at=accepted_at-interval '11 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, turn) = versioned(
        &state,
        &learner,
        "POST",
        &format!("{work}/remedies/next"),
        json!({"idempotency_key":Uuid::now_v7()}),
        "v2",
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    let rid = turn["remedy_id"].as_str().unwrap();
    let audio = format!("{work}/remedies/{rid}/audio");
    let path = format!("{work}/remedies/{rid}/answers");
    let answer = json!({"question_id":rid,"answer":"apple","idempotency_key":Uuid::now_v7()});
    assert_eq!(
        versioned(&state, &learner, "POST", &path, answer.clone(), "v2")
            .await
            .0,
        409
    );
    assert_eq!(
        versioned(&state, &learner, "GET", &audio, Value::Null, "v2")
            .await
            .0,
        200
    );
    sqlx::query("UPDATE wordlists SET classroom_generation=classroom_generation+1 WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        versioned(&state, &learner, "GET", &audio, Value::Null, "v2")
            .await
            .0,
        409
    );
    assert_eq!(
        versioned(&state, &learner, "POST", &path, answer, "v2")
            .await
            .0,
        409
    );
}

#[sqlx::test]
async fn class_v2_six_kinds_are_frozen_and_graded_together(pool: PgPool) {
    use crate::wordlists_support::{
        classroom::{assignment_v2, versioned, with_demo},
        next::published_entry,
    };
    use tsz_rust::speech::AzureSpeechConfig;
    let (state, learner, list) = fixture(&pool, 1).await;
    let mut state = state.with_translation_reviewer_for_test("http://127.0.0.1:9/review");
    state.learning_skills_enabled = true;
    let speech = AzureSpeechConfig::from_pairs([
        ("AZURE_SPEECH_ENABLED".into(), "true".into()),
        ("AZURE_SPEECH_KEY".into(), "unused-in-fixture".into()),
        ("AZURE_SPEECH_REGION".into(), "eastus".into()),
    ])
    .unwrap()
    .unwrap();
    state.follow_along_speech = Some(std::sync::Arc::new(speech.build_follow_along().unwrap()));
    attach_sentence(&pool, &mut state, list).await;
    let store = state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap();
    let translation = crate::translation::skill_translation_entry(&pool, &state).await;
    let bank = published_entry(&pool, "bank", &["银行", "河岸", "储备"]).await;
    let pear = published_entry(&pool, "pear", &["梨子"]).await;
    let peach = published_entry(&pool, "peach", &["桃子"]).await;
    let tomato = published_entry(&pool, "tomato", &["番茄"]).await;
    with_demo(&pool, &*store, pear, "en-GB", "uk").await;
    tsz_rust::lexicon_next::backfill_learning_publications(&pool)
        .await
        .unwrap();
    let (publication,snapshot):(Uuid,Value)=sqlx::query_as("SELECT publication_id,snapshot FROM learning_source.current_publications WHERE entry_id=$1").bind(bank).fetch_one(&pool).await.unwrap();
    let ids: Vec<_> = snapshot["meanings"]["pos"][0]["senses"]
        .as_array()
        .unwrap()
        .iter()
        .take(2)
        .map(|s| {
            s["definitions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["definition_mode"] == "zh_definition")
                .unwrap()["id"]
                .clone()
        })
        .collect();
    let dataset:i64=sqlx::query_scalar("INSERT INTO dictionary.datasets(version,source_name,source_version,rules_version,terms_sha256,regions_sha256,status) VALUES('mixed-demo','Kaikki','fixture','fixture','hash','hash','active') RETURNING id").fetch_one(&pool).await.unwrap();
    for (word, senses) in [
        (
            "bank",
            vec![
                ("a financial institution", "银行"),
                ("side of a river", "河岸"),
                ("a reserve", "储备"),
            ],
        ),
        ("pear", vec![("a soft green fruit", "梨子")]),
        ("peach", vec![("a juicy pink fruit", "桃子")]),
        ("tomato", vec![("a red salad fruit", "番茄")]),
    ] {
        let raw:Vec<_>=senses.into_iter().map(|(english,zh)|json!({"glosses":[english],"translations":[{"code":"zh","word":zh}]})).collect();
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) VALUES($1,$2,$2,'noun',$3,'fixture')").bind(dataset).bind(word).bind(json!(raw)).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,entry_id,position,meaning_selection) VALUES($1,$2,1,$3),($1,$4,2,NULL),($1,$5,3,NULL),($1,$6,4,NULL),($1,$7,5,NULL)").bind(list).bind(bank).bind(json!({"publication_id":publication,"definition_ids":ids})).bind(pear).bind(peach).bind(tomato).bind(translation).execute(&pool).await.unwrap();
    for (i, (word, definition)) in [
        ("window", "窗户"),
        ("moon", "月亮"),
        ("hand", "手掌"),
        ("cloud", "云朵"),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,position,custom_word) VALUES($1,gen_random_uuid(),$2,$3)").bind(list).bind(i as i32+6).bind(json!({"word":word,"definition":definition})).execute(&pool).await.unwrap();
    }
    let kinds = [
        "spelling",
        "translation",
        "follow_along",
        "dictation",
        "single_choice",
        "multi_select",
    ];
    let minima = kinds.iter().map(|k| (k.to_string(), json!(1))).collect();
    let (task, work) = assignment_v2(
        &state,
        &learner,
        &[json!(list)],
        &kinds,
        Value::Object(minima),
    )
    .await;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..32 {
        let (status, turn) = versioned(
            &state,
            &learner,
            "GET",
            &format!("{work}/next"),
            Value::Null,
            "v2",
        )
        .await;
        assert_eq!(status, 200, "{turn}");
        if turn["work"]["status"] == "completed" {
            break;
        }
        let q = &turn["question"];
        assert!(q.is_object(), "{turn}");
        let id = q["id"].as_str().unwrap();
        let kind = q["question_type"].as_str().unwrap();
        seen.insert(kind.to_string());
        let mut input = json!({"question_id":id,"answer":"","idempotency_key":Uuid::now_v7()});
        match kind {
            "spelling" => input["answer"] = json!("wrong"),
            "single_choice" => {
                input["answer"] = q["meaning_choice"]["options"][0]["option_id"].clone()
            }
            "multi_select" => {
                input["selected_option_ids"] = json!([q["multi_select"]["options"][0]["option_id"]])
            }
            "dictation" => {
                assert_eq!(
                    versioned(
                        &state,
                        &learner,
                        "GET",
                        &format!("{work}/questions/{id}/dictation/audio"),
                        Value::Null,
                        "v2"
                    )
                    .await
                    .0,
                    200
                );
                input["answer"] = json!("Apple");
            }
            "translation" => {
                let (code, receipt) = versioned(
                    &state,
                    &learner,
                    "POST",
                    &format!("{work}/questions/{id}/translation"),
                    json!({"action":"reveal","idempotency_key":Uuid::now_v7()}),
                    "v2",
                )
                .await;
                assert_eq!(code, 200, "{receipt}");
                continue;
            }
            "follow_along" => {
                assert_eq!(q["can_skip"], false);
                // Register the parent with the API, then supply the same
                // settled attempt fixture as the speech integration tests.
                let cancel = Uuid::now_v7();
                let path = format!("{work}/questions/{id}/follow-along/attempts/{cancel}");
                assert_eq!(
                    versioned(&state, &learner, "DELETE", &path, Value::Null, "v2")
                        .await
                        .0,
                    204
                );
                let attempt = Uuid::now_v7();
                sqlx::query("INSERT INTO follow_along_attempts(question_id,id,outcome,assessment_version,audio_digest) VALUES ($1::uuid,$2,'uncertain',$3,$4)")
                    .bind(id).bind(attempt).bind(tsz_rust::speech::follow_along::ASSESSMENT_VERSION).bind(vec![0u8;32]).execute(&pool).await.unwrap();
                input["follow_along_attempt_id"] = json!(attempt);
            }
            _ => panic!("{turn}"),
        }
        let (code, receipt) = versioned(
            &state,
            &learner,
            "POST",
            &format!("{work}/answers"),
            input,
            "v2",
        )
        .await;
        assert_eq!(code, 200, "{kind} {receipt}");
        if kind == "follow_along" {
            assert_eq!(receipt["graded"], false);
            assert_eq!(receipt["skipped"], false);
        }
        if kind == "dictation" {
            assert_eq!(receipt["correct"], true);
        }
    }
    assert_eq!(seen, kinds.into_iter().map(str::to_string).collect());
    let (code, report) = versioned(
        &state,
        &learner,
        "GET",
        &format!("/api/v1/teacher/tasks/{task}"),
        Value::Null,
        "v2",
    )
    .await;
    assert_eq!(code, 200, "{report}");
    assert_eq!(report["task"]["completed"], 1, "{report}");
}

#[sqlx::test]
async fn class_v2_spelling_respects_selected_meanings(pool: PgPool) {
    let (state, learner, list) = fixture(&pool, 3).await;
    let entry = list_entry(&pool, list).await;
    let (publication,snapshot):(Uuid,Value)=sqlx::query_as("SELECT publication_id,snapshot FROM learning_source.current_publications WHERE entry_id=$1")
        .bind(entry).fetch_one(&pool).await.unwrap();
    let selected = snapshot["meanings"]["pos"][0]["senses"][1]["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["definition_mode"] == "zh_definition")
        .unwrap()["id"]
        .clone();
    sqlx::query("UPDATE wordlist_items SET meaning_selection=$1 WHERE wordlist_id=$2")
        .bind(json!({"publication_id":publication,"definition_ids":[selected]}))
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let (task, _) = crate::wordlists_support::classroom::assignment_v2(
        &state,
        &learner,
        &[json!(list)],
        &["spelling"],
        json!({}),
    )
    .await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM class_goals WHERE task_id=$1::uuid")
        .bind(task)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 1,
        "one selected sense, even when three are available"
    );
}
