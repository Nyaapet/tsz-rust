use super::*;

#[sqlx::test]
async fn disabled_practice_is_reported_only_for_an_accessible_wordlist(pool: PgPool) {
    let (state, owner, list) = setup(&pool).await;
    let path = format!("/api/v1/me/wordlists/{list}/follow-along");
    let mut holding = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(owner.subject)
        .execute(&mut *holding)
        .await
        .unwrap();
    let (status, body) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        call(&state, &owner, "GET", &path, Value::Null),
    )
    .await
    .expect("preview should not wait for the wordlist owner lock");
    holding.rollback().await.unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({"available":false,"eligible_count":0}));

    let entry = format!("{path}/entry");
    let (status, body) = call(&state, &owner, "GET", &entry, Value::Null).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({"available":false}));
    let (_, other, _) = setup(&pool).await;
    assert_eq!(
        call(&state, &other, "GET", &entry, Value::Null).await.0,
        404
    );
    assert_eq!(call(&state, &other, "GET", &path, Value::Null).await.0, 404);
}

#[sqlx::test]
async fn negotiated_follow_along_readiness_preserves_the_round_accent(pool: PgPool) {
    let (mut state, learner, list, _, _) = equipped(&pool).await;
    let path = format!("/api/v1/me/wordlists/{list}/follow-along");
    let flags = ",follow-along-readiness-v1";
    let (status, fresh) =
        task_call_with_capability(&state, &learner, "GET", &path, Value::Null, flags).await;
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(
        fresh["readiness"],
        json!({"state":"start","locale":"en-GB"})
    );
    let (status, started) = call(
        &state,
        &learner,
        "POST",
        &path,
        json!({
            "operation_id": Uuid::now_v7()
        }),
    )
    .await;
    assert_eq!(status, 200, "{started}");
    sqlx::query("UPDATE student_profiles SET english_variant='AmE' WHERE user_id=$1")
        .bind(learner.subject)
        .execute(&pool)
        .await
        .unwrap();
    state.follow_along_speech = None;
    let (_, resume) =
        task_call_with_capability(&state, &learner, "GET", &path, Value::Null, flags).await;
    assert_eq!(
        resume,
        json!({
            "available":false,"eligible_count":0,
            "readiness":{"state":"resume","locale":"en-GB"}
        })
    );
    let entry = format!("{path}/entry");
    let (status, accessible) =
        task_call_with_capability(&state, &learner, "GET", &entry, Value::Null, flags).await;
    assert_eq!(status, 200, "{accessible}");
    assert_eq!(accessible, json!({"available":true}));
    let (_, legacy_entry) = call(&state, &learner, "GET", &entry, Value::Null).await;
    assert_eq!(legacy_entry, json!({"available":false}));
    let (_, legacy) = call(&state, &learner, "GET", &path, Value::Null).await;
    assert_eq!(legacy, json!({"available":false,"eligible_count":0}));
}

use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;
use tsz_rust::{
    auth::extract::AuthUser,
    platform::storage::{
        MemoryAdapter, StoragePolicy, StoragePrivacy, StorageRegistry, StorageSpace,
    },
    speech::{AzureSpeechConfig, follow_along::ASSESSMENT_VERSION},
    state::AppState,
};

#[sqlx::test]
async fn only_current_uncanceled_assessments_can_advance_once(pool: PgPool) {
    let (state, learner, list, entries, keys) = equipped(&pool).await;
    let list_path = format!("/api/v1/me/wordlists/{list}/follow-along");
    // A detail-page entry check must stay independent of the candidate projection.
    let mut holding = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE wordlist_items IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *holding)
        .await
        .unwrap();
    let entry = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        call(
            &state,
            &learner,
            "GET",
            &format!("{list_path}/entry"),
            Value::Null,
        ),
    )
    .await
    .expect("entry check should not read wordlist items");
    assert_eq!(
        entry,
        (axum::http::StatusCode::OK, json!({"available":true}))
    );
    holding.rollback().await.unwrap();
    let availability = call(&state, &learner, "GET", &list_path, Value::Null).await;
    assert_eq!(
        availability,
        (
            200.try_into().unwrap(),
            json!({"available":true,"eligible_count":2})
        )
    );
    let start = json!({"operation_id":Uuid::now_v7()});
    let (left, right) = tokio::join!(
        call(&state, &learner, "POST", &list_path, start.clone()),
        call(
            &state,
            &learner,
            "POST",
            &list_path,
            json!({"operation_id":Uuid::now_v7()})
        ),
    );
    assert_eq!(left.0, 200, "{}", left.1);
    assert_eq!(right, left);
    let run = left.1;
    assert_eq!(run["total_count"], 2);
    let q = &run["current_question"];
    assert_eq!(q["position"], 1);
    assert_eq!(q["word"], "apple");
    assert_eq!(q["locale"], "en-GB");
    assert_eq!(
        q["meanings"],
        json!([
            {"text":"测试中文","cefr":"A1"}, {"text":"专用词义","cefr":"A1"}
        ])
    );
    let path = format!(
        "/api/v1/me/follow-along-runs/{}",
        run["id"].as_str().unwrap()
    );
    let question = q["id"].as_str().unwrap();
    let audio = format!("{path}/questions/{question}/audio");
    let signed = call(&state, &learner, "GET", &audio, Value::Null).await;
    assert_eq!(signed.0, 200, "{}", signed.1);
    assert!(signed.1["url"].as_str().unwrap().contains(&keys[0]));
    let (_, other, _) = setup(&pool).await;
    assert_eq!(call(&state, &other, "GET", &path, Value::Null).await.0, 404);
    assert_eq!(
        call(&state, &other, "GET", &audio, Value::Null).await.0,
        404
    );

    // Silence reaches the true assessment code and returns locally before any provider I/O.
    let attempt_id = Uuid::now_v7();
    let attempt = format!("{path}/questions/{question}/attempts/{attempt_id}");
    let silence = put_silence(&state, &learner, &attempt).await;
    assert_eq!(silence.0, 200, "{}", silence.1);
    assert_eq!(
        silence.1,
        json!({"attempt_id":attempt_id,"outcome":"no_speech"})
    );
    assert_eq!(put_silence(&state, &learner, &attempt).await, silence);
    let mut other_wav = SILENCE_WAV.to_vec();
    *other_wav.last_mut().unwrap() = 1;
    let reused = put_wav(&state, &learner, &attempt, Body::from(other_wav)).await;
    assert_eq!(reused.0, 409);
    assert_eq!(reused.1["code"], "idempotency_conflict");
    let advance = format!("{path}/advance");
    let no_speech =
        json!({"operation_id":Uuid::now_v7(),"question_id":question,"attempt_id":attempt_id});
    assert_eq!(
        call(&state, &learner, "POST", &advance, no_speech).await.0,
        409
    );

    let canceled = Uuid::now_v7();
    let canceled_path = format!("{path}/questions/{question}/attempts/{canceled}");
    assert_eq!(
        call(&state, &learner, "DELETE", &canceled_path, Value::Null)
            .await
            .0,
        204
    );
    assert_eq!(put_silence(&state, &learner, &canceled_path).await.0, 409);
    let pending = Uuid::now_v7();
    sqlx::query("INSERT INTO follow_along_attempts(question_id,id,lease_id,lease_expires_at,audio_digest) VALUES($1,$2,$3,clock_timestamp()+interval '3 minutes',$4)")
        .bind(Uuid::parse_str(question).unwrap()).bind(pending).bind(Uuid::now_v7()).bind(Sha256::digest(SILENCE_WAV).as_slice()).execute(&pool).await.unwrap();
    let pending_path = format!("{path}/questions/{question}/attempts/{pending}");
    let in_progress = put_silence(&state, &learner, &pending_path).await;
    assert_eq!(in_progress.0, 409);
    assert_eq!(in_progress.1["code"], "follow_along_attempt_in_progress");
    let another_attempt = format!("{path}/questions/{question}/attempts/{}", Uuid::now_v7());
    assert_eq!(
        put_silence(&state, &learner, &another_attempt).await.1["code"],
        "follow_along_attempt_in_progress"
    );
    assert_eq!(
        call(&state, &learner, "DELETE", &pending_path, Value::Null)
            .await
            .0,
        204
    );

    // Simulate a successful provider response already settled for this attempt.
    let confirmed = Uuid::now_v7();
    sqlx::query("INSERT INTO follow_along_attempts(question_id,id,outcome,assessment_version,audio_digest) VALUES($1,$2,'confirmed',$3,$4)")
        .bind(Uuid::parse_str(question).unwrap()).bind(confirmed).bind(ASSESSMENT_VERSION).bind(Sha256::digest(SILENCE_WAV).as_slice()).execute(&pool).await.unwrap();
    let operation =
        json!({"operation_id":Uuid::now_v7(),"question_id":question,"attempt_id":confirmed});
    let changed = call(&state, &learner, "POST", &advance, operation.clone()).await;
    assert_eq!(changed.0, 200, "{}", changed.1);
    assert_eq!(changed.1["confirmed_count"], 1);
    let progress_path = format!("/api/v1/me/wordlists/{list}/learning-progress");
    let (status, progress) = call(&state, &learner, "GET", &progress_path, Value::Null).await;
    assert_eq!(status, 200, "{progress}");
    let spoken = progress["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item_id"] == json!(entries[0]))
        .unwrap();
    assert_eq!(
        spoken["read_aloud"],
        json!({"question_type":"follow_along","answered":1,"graded":1,"correct":1})
    );
    assert!(
        spoken["units"]
            .as_array()
            .unwrap()
            .iter()
            .all(|unit| unit["results"] == json!([]))
    );
    assert_eq!(changed.1["current_question"]["position"], 2);
    assert_eq!(
        call(&state, &learner, "POST", &advance, operation).await,
        changed
    );
    assert_eq!(
        call(&state, &learner, "GET", &audio, Value::Null).await.0,
        409
    );

    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND entry_id=$2")
        .bind(list)
        .bind(entries[1])
        .execute(&pool)
        .await
        .unwrap();
    let preview = call(&state, &learner, "GET", &list_path, Value::Null).await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(
        preview.1["eligible_count"], 2,
        "preview describes the active snapshot"
    );
    let redacted = call(&state, &learner, "GET", &path, Value::Null).await;
    let next = &redacted.1["current_question"];
    assert_eq!(
        next,
        &json!({"id":changed.1["current_question"]["id"],"position":2,
        "word":"","part_of_speech":null,"ipa":null,"locale":"en-GB","meanings":[],"content_available":false})
    );
    let finish = call(
        &state,
        &learner,
        "POST",
        &advance,
        json!({
            "operation_id":Uuid::now_v7(),"question_id":next["id"],"attempt_id":null
        }),
    )
    .await;
    assert_eq!(finish.0, 200, "{}", finish.1);
    assert_eq!(
        finish.1,
        json!({"id":run["id"],"wordlist_id":list,"state":"completed",
        "total_count":2,"handled_count":2,"confirmed_count":1,"uncertain_count":0,
        "skipped_count":0,"unpracticed_count":1,"current_question":null})
    );
    assert_eq!(
        call(&state, &learner, "GET", &path, Value::Null).await,
        finish
    );
    assert_eq!(
        call(&state, &learner, "POST", &list_path, start).await,
        finish
    );
    let (answers, memory): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM learning_answers), (SELECT count(*) FROM learning_memory_events)",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!((answers, memory), (0, 0));
}

#[sqlx::test]
async fn early_finish_counts_only_committed_progress(pool: PgPool) {
    let (state, learner, list, _, _) = equipped(&pool).await;
    let list_path = format!("/api/v1/me/wordlists/{list}/follow-along");
    let start = json!({"operation_id":Uuid::now_v7()});
    let (status, run) = call(&state, &learner, "POST", &list_path, start).await;
    assert_eq!(status, 200, "{run}");
    let path = format!(
        "/api/v1/me/follow-along-runs/{}",
        run["id"].as_str().unwrap()
    );
    let skip = call(&state, &learner, "POST", &format!("{path}/advance"),
        json!({"operation_id":Uuid::now_v7(),"question_id":run["current_question"]["id"],"attempt_id":null})).await;
    assert_eq!(skip.0, 200, "{}", skip.1);
    assert_eq!(skip.1["skipped_count"], 1);
    let finish = json!({"operation_id":Uuid::now_v7()});
    let finished = call(
        &state,
        &learner,
        "POST",
        &format!("{path}/finish"),
        finish.clone(),
    )
    .await;
    assert_eq!(finished.0, 200, "{}", finished.1);
    assert_eq!(
        finished.1,
        json!({"id":run["id"],"wordlist_id":list,"state":"completed",
        "total_count":2,"handled_count":1,"confirmed_count":0,"uncertain_count":0,
        "skipped_count":1,"unpracticed_count":1,"current_question":null})
    );
    assert_eq!(
        call(&state, &learner, "POST", &format!("{path}/finish"), finish).await,
        finished
    );
    let new = call(
        &state,
        &learner,
        "POST",
        &list_path,
        json!({"operation_id":Uuid::now_v7()}),
    )
    .await;
    assert_eq!(new.0, 200, "{}", new.1);
    assert_ne!(new.1["id"], run["id"]);
}

async fn equipped(pool: &PgPool) -> (AppState, AuthUser, Uuid, [Uuid; 3], [String; 2]) {
    equipped_with_draft(pool, |_| {}).await
}
async fn equipped_with_draft(
    pool: &PgPool,
    edit: impl FnOnce(&mut Value),
) -> (AppState, AuthUser, Uuid, [Uuid; 3], [String; 2]) {
    let (mut state, auth, list) = setup(pool).await;
    let config = AzureSpeechConfig::from_pairs([
        ("AZURE_SPEECH_ENABLED".into(), "true".into()),
        ("AZURE_SPEECH_KEY".into(), "unused-in-silence-tests".into()),
        ("AZURE_SPEECH_REGION".into(), "eastus".into()),
    ])
    .unwrap()
    .unwrap();
    state.follow_along_speech = Some(Arc::new(config.build_follow_along().unwrap()));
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
    state.object_storage = StorageRegistry::from_stores([store.clone()]).unwrap();
    let first: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(pool)
            .await
            .unwrap();
    let second = wordlists_support::next::entry(pool, "pear").await;
    let third = wordlists_support::next::entry(pool, "peach").await;
    let uk_first =
        wordlists_support::classroom::with_demo_draft(pool, &*store, first, "en-GB", "uk", edit)
            .await;
    let uk_second = with_demo(pool, &*store, second, "en-GB", "uk").await;
    with_demo(pool, &*store, third, "en-US", "us").await;
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,entry_id,position) VALUES($1,$2,1),($1,$3,2)",
    )
    .bind(list)
    .bind(second)
    .bind(third)
    .execute(pool)
    .await
    .unwrap();
    (
        state,
        auth,
        list,
        [first, second, third],
        [uk_first, uk_second],
    )
}

#[sqlx::test]
async fn class_follow_along_rejects_no_speech_and_records_skip_without_a_grade(pool: PgPool) {
    use wordlists_support::classroom::{assignment, request};
    let (state, learner, list, _, _) = equipped(&pool).await;
    tsz_rust::lexicon_next::backfill_learning_publications(&pool)
        .await
        .unwrap();
    publish_list(&pool, list).await;
    let (task, work) = assignment(&state, &learner, &json!(list), &["follow_along"]).await;
    sqlx::query("UPDATE class_goals SET position=position+10 WHERE task_id=$1::uuid")
        .bind(&task)
        .execute(&pool)
        .await
        .unwrap();
    let (status, turn) = request(
        &state,
        &learner,
        "GET",
        &format!("{work}/next"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{turn}");
    let q = &turn["question"];
    let id = q["id"].as_str().unwrap();
    assert_eq!(q["question_type"], "follow_along");
    assert_eq!(q["follow_along"]["position"], 11);
    assert_eq!(q["follow_along"]["content_available"], true);
    let path = format!("{work}/questions/{id}/follow-along");
    assert_eq!(
        request(
            &state,
            &learner,
            "GET",
            &format!("{path}/audio"),
            Value::Null
        )
        .await
        .0,
        200
    );
    let attempt = Uuid::now_v7();
    let (status, assessed) =
        put_silence(&state, &learner, &format!("{path}/attempts/{attempt}")).await;
    assert_eq!(status, 200, "{assessed}");
    assert_eq!(assessed["outcome"], "no_speech");
    let mut submission = json!({"question_id":id,"answer":"","follow_along_attempt_id":attempt,"idempotency_key":Uuid::now_v7()});
    let path = format!("{work}/answers");
    assert_eq!(
        request(&state, &learner, "POST", &path, submission.clone())
            .await
            .0,
        409
    );
    submission
        .as_object_mut()
        .unwrap()
        .remove("follow_along_attempt_id");
    let (status, reply) = request(&state, &learner, "POST", &path, submission).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["graded"], false);
    let (_, detail) = request(
        &state,
        &learner,
        "GET",
        &format!("/api/v1/teacher/tasks/{task}"),
        Value::Null,
    )
    .await;
    assert_eq!(detail["task"]["accuracy"], Value::Null);
    assert_eq!(detail["members"][0]["progress"]["answered"], 1);
    assert_eq!(detail["members"][0]["progress"]["graded"], 0);
    let (status, overview) = request(
        &state,
        &learner,
        "GET",
        &format!("/api/v1/me/wordlists/{list}/learning-progress"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{overview}");
    assert!(
        !overview["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["units"]
                .as_array()
                .unwrap()
                .iter()
                .any(|unit| unit["results"]
                    .as_array()
                    .is_some_and(|results| !results.is_empty()))),
        "{overview}"
    );
    let (_, next) = request(
        &state,
        &learner,
        "GET",
        &format!("{work}/next"),
        Value::Null,
    )
    .await;
    let id = next["question"]["id"].as_str().unwrap();
    sqlx::query("UPDATE wordlists SET classroom_generation=classroom_generation+1 WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let (status, expired) = request(
        &state,
        &learner,
        "GET",
        &format!("{work}/questions/{id}/follow-along/audio"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 409, "{expired}");
    assert_eq!(expired["code"], "learning_task_conflict", "{expired}");
}

#[sqlx::test]
async fn published_short_phrase_with_matching_demo_is_available_in_both_follow_along_paths(
    pool: PgPool,
) {
    let (state, learner, list, _, _) = equipped(&pool).await;
    let store = state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap();
    let phrase = wordlists_support::next::entry(&pool, "seed coat").await;
    let missing_audio = wordlists_support::next::entry(&pool, "pollen grain").await;
    sqlx::query("UPDATE lexicon_next.entries SET kind='phrase' WHERE id=ANY($1)")
        .bind([phrase, missing_audio])
        .execute(&pool)
        .await
        .unwrap();
    with_demo(&pool, &*store, phrase, "en-GB", "uk").await;
    tsz_rust::lexicon_next::backfill_learning_publications(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,entry_id,position) VALUES($1,$2,0),($1,$3,1)",
    )
    .bind(list)
    .bind(phrase)
    .bind(missing_audio)
    .execute(&pool)
    .await
    .unwrap();
    let path = format!("/api/v1/me/wordlists/{list}/follow-along");
    let (status, availability) = call(&state, &learner, "GET", &path, Value::Null).await;
    assert_eq!(status, 200, "{availability}");
    assert_eq!(availability["eligible_count"], 1, "{availability}");
    let (status, run) = call(
        &state,
        &learner,
        "POST",
        &path,
        json!({"operation_id":Uuid::now_v7()}),
    )
    .await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["current_question"]["word"], "seed coat");

    let plans = "/api/v1/me/learning-plans";
    let input = json!({"follow_along_mode":"only_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null});
    let preview = task_call(
        &state,
        &learner,
        "POST",
        &format!("{plans}/preview"),
        input.clone(),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 1, "{}", preview.1);
    let mut create = input;
    create["name"] = json!("短语跟读");
    create["idempotency_key"] = json!(Uuid::now_v7());
    create["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let plan = task_call(&state, &learner, "POST", plans, create).await;
    assert_eq!(plan.0, 200, "{}", plan.1);
    let run = task_call(
        &state,
        &learner,
        "POST",
        &format!("{plans}/{}/runs", plan.1["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
    )
    .await;
    assert_eq!(run.0, 200, "{}", run.1);
    let page = task_call(
        &state,
        &learner,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run.1["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.1);
    assert_eq!(page.1["items"][0]["follow_along"]["word"], "seed coat");
}

use crate::wordlists_support::classroom::with_demo;

const SILENCE_WAV: &[u8] = b"RIFF\x26\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00data\x02\x00\x00\x00\x00\x00";

async fn put_silence(
    state: &AppState,
    auth: &AuthUser,
    path: &str,
) -> (axum::http::StatusCode, Value) {
    put_wav(state, auth, path, Body::from(SILENCE_WAV)).await
}

async fn put_wav(
    state: &AppState,
    auth: &AuthUser,
    path: &str,
    wav: Body,
) -> (axum::http::StatusCode, Value) {
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", auth.security_version)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "audio/wav")
                .header(
                    "X-TSZ-Learning-Capabilities",
                    "mastery-v1,practice-config-v1,wordlist-spelling-v1,mixed-follow-along-v1",
                )
                .body(wav)
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[sqlx::test]
async fn next_practice_reaches_words_past_the_first_ten(pool: PgPool) {
    let (state, learner, list, _, _) = equipped(&pool).await;
    let store = state
        .object_storage
        .get(&StorageSpace::parse("audio").unwrap())
        .unwrap();
    sqlx::query("UPDATE wordlist_items SET position=position+20 WHERE wordlist_id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    for (position, word) in [
        "acorn", "beech", "birch", "cedar", "cherry", "cypress", "elm", "fir", "hazel", "holly",
        "juniper", "larch", "laurel", "maple", "oak", "pine", "poplar", "spruce", "willow", "yew",
        "alder", "aspen", "hemlock", "mimosa", "sequoia", "tamarack",
    ]
    .into_iter()
    .enumerate()
    {
        let entry = wordlists_support::next::entry(&pool, word).await;
        if position < 16 {
            // The coarse SQL filter sees a retained British recording, but it is
            // attached to the US form and cannot supply this British reading.
            with_demo(&pool, &*store, entry, "en-GB", "us").await;
        } else if position == 16 {
            with_demo(&pool, &*store, entry, "en-US", "us").await;
        } else {
            with_demo(&pool, &*store, entry, "en-GB", "uk").await;
        }
        let position = if position < 17 {
            position as i32
        } else {
            position as i32 + 6
        };
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,entry_id,position) VALUES($1,$2,$3)")
            .bind(list)
            .bind(entry)
            .bind(position)
            .execute(&pool)
            .await
            .unwrap();
    }
    let list_path = format!("/api/v1/me/wordlists/{list}/follow-along");
    let (status, availability) = call(&state, &learner, "GET", &list_path, Value::Null).await;
    assert_eq!(status, 200, "{availability}");
    assert_eq!(availability["eligible_count"], 10);
    let start = || json!({"operation_id":Uuid::now_v7()});
    let (status, mut run) = call(&state, &learner, "POST", &list_path, start()).await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["current_question"]["word"], "apple");
    let advance_path = format!(
        "/api/v1/me/follow-along-runs/{}/advance",
        run["id"].as_str().unwrap()
    );
    for _ in 0..10 {
        let (status, updated) = call(&state, &learner, "POST", &advance_path, json!({
            "operation_id":Uuid::now_v7(),"question_id":run["current_question"]["id"],"attempt_id":null
        })).await;
        assert_eq!(status, 200, "{updated}");
        run = updated;
    }
    assert_eq!(run["state"], "completed");
    let (status, second) = call(&state, &learner, "POST", &list_path, start()).await;
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["current_question"]["word"], "tamarack");
    assert_eq!(second["total_count"], 10);
    let finish_path = format!(
        "/api/v1/me/follow-along-runs/{}/finish",
        second["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&state, &learner, "POST", &finish_path, start())
            .await
            .0,
        200
    );
    let (status, resumed) = call(&state, &learner, "POST", &list_path, start()).await;
    assert_eq!(status, 200, "{resumed}");
    assert_eq!(resumed["current_question"]["word"], "tamarack");
    let (status, wrapped) = call(&state, &learner, "POST", &format!(
        "/api/v1/me/follow-along-runs/{}/advance", resumed["id"].as_str().unwrap()
    ), json!({"operation_id":Uuid::now_v7(),"question_id":resumed["current_question"]["id"],"attempt_id":null})).await;
    assert_eq!(status, 200, "{wrapped}");
    assert_eq!(wrapped["current_question"]["word"], "apple");
}

#[sqlx::test]
async fn assessment_rate_caps_new_work_but_replays_completed_attempts(pool: PgPool) {
    let (state, learner, list, _, _) = equipped(&pool).await;
    let (status, run) = call(
        &state,
        &learner,
        "POST",
        &format!("/api/v1/me/wordlists/{list}/follow-along"),
        json!({"operation_id":Uuid::now_v7()}),
    )
    .await;
    assert_eq!(status, 200, "{run}");
    let path = format!(
        "/api/v1/me/follow-along-runs/{}/questions/{}/attempts",
        run["id"].as_str().unwrap(),
        run["current_question"]["id"].as_str().unwrap()
    );
    let first = format!("{path}/{}", Uuid::now_v7());
    let accepted = put_silence(&state, &learner, &first).await;
    assert_eq!(accepted.0, 200, "{}", accepted.1);
    assert_eq!(put_silence(&state, &learner, &first).await, accepted);
    for _ in 1..30 {
        let observed = put_silence(&state, &learner, &format!("{path}/{}", Uuid::now_v7())).await;
        assert_eq!(observed.0, 200, "{}", observed.1);
    }
    let blocked = put_silence(&state, &learner, &format!("{path}/{}", Uuid::now_v7())).await;
    assert_eq!(blocked.0, 429, "{}", blocked.1);
    assert_eq!(blocked.1["code"], "speech_rate_limited");
    assert_eq!(put_silence(&state, &learner, &first).await, accepted);
}

#[sqlx::test]
async fn task_follow_along_requires_a_saved_evaluation_and_recovers_the_progress(pool: PgPool) {
    let (mut state, learner, list, _, keys) = equipped(&pool).await;
    // The audio fixture inserts frozen publications directly, as an older deployment would.
    tsz_rust::lexicon_next::backfill_learning_publications(&pool)
        .await
        .unwrap();
    state.learning_memory_enabled = true;
    let plans = "/api/v1/me/learning-plans";
    let body = json!({"follow_along_mode":"only_v1","practice_mode":"mastery_v1",
        "task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null});
    let preview = task_call(
        &state,
        &learner,
        "POST",
        &format!("{plans}/preview"),
        body.clone(),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 2);
    let mut create = body;
    create["name"] = json!("Follow-along task fixture");
    create["idempotency_key"] = json!(Uuid::now_v7());
    create["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let plan = task_call(&state, &learner, "POST", plans, create).await;
    assert_eq!(plan.0, 200, "{}", plan.1);
    let id = plan.1["task"]["id"].as_str().unwrap();
    let start = json!({"idempotency_key":Uuid::now_v7(),
        "expected_revision":plan.1["task"]["revision"],"after_run_id":null});
    let run = task_call(
        &state,
        &learner,
        "POST",
        &format!("{plans}/{id}/runs"),
        start,
    )
    .await;
    assert_eq!(run.0, 200, "{}", run.1);
    let run_id = run.1["id"].as_str().unwrap();
    let route = format!("/api/v1/me/learning-runs/{run_id}");
    let page = task_call(
        &state,
        &learner,
        "GET",
        &format!("{route}/questions"),
        Value::Null,
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.1);
    let question = &page.1["items"][0];
    let question_id = question["id"].as_str().unwrap();
    assert!(question["follow_along"]["word"].is_string());
    let speech = format!("{route}/questions/{question_id}/follow-along");
    let audio = task_call(
        &state,
        &learner,
        "GET",
        &format!("{speech}/audio"),
        Value::Null,
    )
    .await;
    assert_eq!(audio.0, 200, "{}", audio.1);
    assert!(
        keys.iter()
            .any(|key| audio.1["url"].as_str().unwrap().contains(key))
    );
    let answer = format!("{route}/answers");
    let attempt_id = Uuid::now_v7();
    let attempt = format!("{speech}/attempts/{attempt_id}");
    let input = json!({"question_id":question_id,"answer":"","idempotency_key":Uuid::now_v7(),
        "follow_along_attempt_id":attempt_id});
    assert_eq!(
        task_call(&state, &learner, "POST", &answer, input.clone())
            .await
            .0,
        409
    );
    let silent = put_silence(&state, &learner, &attempt).await;
    assert_eq!(silent.0, 200, "{}", silent.1);
    assert_eq!(silent.1["outcome"], "no_speech");
    assert_eq!(
        task_call(&state, &learner, "POST", &answer, input.clone())
            .await
            .0,
        409
    );
    sqlx::query(
        "UPDATE follow_along_attempts SET outcome='uncertain' WHERE question_id=$1 AND id=$2",
    )
    .bind(Uuid::parse_str(question_id).unwrap())
    .bind(attempt_id)
    .execute(&pool)
    .await
    .unwrap();
    let receipt = task_call(&state, &learner, "POST", &answer, input.clone()).await;
    assert_eq!(receipt.0, 200, "{}", receipt.1);
    assert_eq!(
        receipt.1["question"]["feedback"]["follow_along_outcome"],
        "uncertain"
    );
    assert_eq!(receipt.1["run"]["answered_count"], 1);
    assert_eq!(receipt.1["run"]["target_count"], 2);
    let path = format!("/api/v1/me/wordlists/{list}/learning-progress");
    let (status, progress) = call(&state, &learner, "GET", &path, Value::Null).await;
    assert_eq!(status, 200, "{progress}");
    let results: Vec<_> = progress["items"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|i| i["units"].as_array().unwrap())
        .flat_map(|u| u["results"].as_array().unwrap())
        .collect();
    assert_eq!(
        results,
        [&json!({"question_type":"follow_along","answered":1,"graded":0,"correct":0})]
    );
    let versions: (String, String) = sqlx::query_as(
        "SELECT a.grading_version, spoken.assessment_version FROM learning_answers a
         JOIN follow_along_attempts spoken ON spoken.question_id=a.question_id AND spoken.id=$2
         WHERE a.id=$1",
    )
    .bind(Uuid::parse_str(receipt.1["answer_id"].as_str().unwrap()).unwrap())
    .bind(attempt_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        versions,
        (
            "azure_word_follow_along_v1".to_owned(),
            ASSESSMENT_VERSION.to_owned(),
        ),
        "task history keeps the v1 grading identifier while attempts record the current assessment"
    );
    let replay = task_call(&state, &learner, "POST", &answer, input).await;
    assert_eq!(replay.0, 200, "{}", replay.1);
    assert_eq!(replay.1["answer_id"], receipt.1["answer_id"]);
    assert_eq!(
        replay.1["question"]["feedback"],
        receipt.1["question"]["feedback"]
    );
    assert_eq!(replay.1["run"]["answered_count"], 1);
    let reloaded = task_call(
        &state,
        &learner,
        "GET",
        &format!("{route}/questions"),
        Value::Null,
    )
    .await;
    assert_eq!(
        reloaded.1["items"][0]["feedback"]["follow_along_outcome"],
        "uncertain"
    );
    let skip = task_call(
        &state,
        &learner,
        "POST",
        &answer,
        json!({"question_id":reloaded.1["items"][1]["id"],"answer":"",
            "idempotency_key":Uuid::now_v7(),"follow_along_attempt_id":null}),
    )
    .await;
    assert_eq!(skip.0, 200, "{}", skip.1);
    assert_eq!(
        skip.1["question"]["feedback"]["follow_along_outcome"],
        "skipped"
    );
    assert_eq!(skip.1["run"]["state"], "completed");
    assert_eq!(skip.1["run"]["answered_count"], 2);
    let memory: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_memory_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(memory, 0);
    assert_eq!(
        call(
            &state,
            &learner,
            "GET",
            &format!("{route}/questions"),
            Value::Null
        )
        .await
        .0,
        404
    );
}

#[sqlx::test]
async fn mixed_readiness_separates_source_supply_and_first_batch(pool: PgPool) {
    let (state, learner, list, entries, _) = equipped(&pool).await;
    tsz_rust::lexicon_next::backfill_learning_publications(&pool)
        .await
        .unwrap();
    let preview_path = "/api/v1/me/learning-plans/preview";
    let input = json!({
        "follow_along_mode":"mixed_v1","practice_mode":"mastery_v1",
        "task_type":"daily","wordlist_ids":[list],"daily_question_count":1,"schedule":null
    });
    let (status, legacy) = task_call(&state, &learner, "POST", preview_path, input.clone()).await;
    assert_eq!(status, 200, "{legacy}");
    assert!(legacy.get("practice_readiness").is_none());
    let (status, preview) = task_call_with_capability(
        &state,
        &learner,
        "POST",
        preview_path,
        input.clone(),
        ",practice-readiness-v1",
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(
        preview["preview_fingerprint"],
        legacy["preview_fingerprint"]
    );
    let rows = preview["practice_readiness"]
        .as_array()
        .expect("readiness rows");
    let row = |kind: &str| rows.iter().find(|r| r["question_type"] == kind).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(row("follow_along")["source_count"], 2);
    assert_eq!(row("follow_along")["first_batch_count"], 1);
    assert!(row("spelling")["source_count"].as_u64().unwrap() > 0);
    assert_eq!(row("spelling")["first_batch_count"], 0);
    assert_eq!(row("spelling")["reasons"], json!(["not_in_first_batch"]));
    let mut create = input;
    create["name"] = json!("A1 word choice and formal audio");
    create["idempotency_key"] = json!(Uuid::now_v7());
    create["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let (status, plan) = task_call(
        &state,
        &learner,
        "POST",
        "/api/v1/me/learning-plans",
        create,
    )
    .await;
    assert_eq!(status, 200, "{plan}");
    let task = plan["task"]["id"].as_str().unwrap();
    let (status, run) = task_call(
        &state, &learner, "POST", &format!("/api/v1/me/learning-plans/{task}/runs"),
        json!({"idempotency_key": Uuid::now_v7(), "expected_revision":plan["task"]["revision"],"after_run_id":null})
    ).await;
    assert_eq!(status, 200, "{run}");
    let run_id = run["id"].as_str().unwrap();
    let (status, questions) = task_call(
        &state,
        &learner,
        "GET",
        &format!("/api/v1/me/learning-runs/{run_id}/questions"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{questions}");
    assert_eq!(questions["items"].as_array().unwrap().len(), 1);
    assert!(questions["items"][0]["follow_along"].is_object());

    let (status, wrong_accent) = call(
        &state,
        &learner,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[entries[2]]),
    )
    .await;
    assert_eq!(status, 200, "{wrong_accent}");
    let (status, preview) = task_call_with_capability(
        &state,
        &learner,
        "POST",
        preview_path,
        json!({"follow_along_mode":"only_v1","practice_mode":"mastery_v1",
            "task_type":"longterm","wordlist_ids":[wrong_accent["id"]],
            "daily_question_count":null,"schedule":null}),
        ",practice-readiness-v1",
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["can_create"], false);
    assert_eq!(
        preview["practice_readiness"],
        json!([{
            "question_type":"follow_along","source_count":0,"first_batch_count":0,
            "reasons":["missing_official_audio"]
        }])
    );
}

#[sqlx::test]
async fn resumable_practice_omits_new_first_batch_diagnostics(pool: PgPool) {
    let (state, learner, list) = setup(&pool).await;
    let (status, preview) = task_call_with_capability(
        &state,
        &learner,
        "POST",
        "/api/v1/me/learning-plans/preview",
        json!({"task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,
            "schedule":null,"practice_mode":"mastery_v1","reuse_active":true,
            "question_type":"form_spelling_zh_to_en"}),
        ",choice-v1,choice-en-to-zh-v1,strict-choice-v1,multi-select-v1,practice-readiness-v1",
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert!(preview.get("practice_readiness").is_none(), "{preview}");
}

async fn task_call(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
) -> (axum::http::StatusCode, Value) {
    task_call_with_capability(state, auth, method, path, body, "").await
}

async fn task_call_with_capability(
    state: &AppState,
    auth: &AuthUser,
    method: &str,
    path: &str,
    body: Value,
    capability_suffix: &str,
) -> (axum::http::StatusCode, Value) {
    let token = state
        .token_manager
        .generate_with_version(auth.subject, "student", auth.security_version)
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header(
                    "X-TSZ-Learning-Capabilities",
                    format!("mastery-v1,practice-config-v1,wordlist-spelling-v1,mixed-follow-along-v1{capability_suffix}"),
                )
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[sqlx::test]
async fn adaptive_wordlist_mixes_spelling_and_follow_along_without_voice_mastery(pool: PgPool) {
    let (state, auth, list, _, _) = equipped(&pool).await;
    tsz_rust::lexicon_next::backfill_learning_publications(&pool)
        .await
        .unwrap();
    let caps = ",choice-v1,choice-en-to-zh-v1,strict-choice-v1,multi-select-v1,adaptive-wordlist-v1,practice-readiness-v1";
    let mut body = json!({"task_type":"longterm","wordlist_ids":[list],"schedule":null,"daily_question_count":null,
        "practice_mode":"adaptive_v1","follow_along_mode":"mixed_v1"});
    let plans = "/api/v1/me/learning-plans";
    let (status, p) = task_call_with_capability(
        &state,
        &auth,
        "POST",
        &format!("{plans}/preview"),
        body.clone(),
        caps,
    )
    .await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["can_create"], true, "{p}");
    assert!(
        p.get("practice_readiness").is_none(),
        "adaptive runs use word counts"
    );
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p["preview_fingerprint"].clone();
    body["name"] = json!("跟读混练");
    body["reuse_active"] = json!(true);
    let (status, plan) = task_call_with_capability(&state, &auth, "POST", plans, body, caps).await;
    assert_eq!(status, 200, "{plan}");
    let (status, run) = task_call_with_capability(
        &state,
        &auth,
        "POST",
        &format!("{plans}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        json!({"idempotency_key":Uuid::now_v7(),"expected_revision":1,"after_run_id":null}),
        caps,
    )
    .await;
    assert_eq!(status, 200, "{run}");
    let path = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let mut spoken = 0;
    for turn in 1..=4 {
        let (_, page) = task_call_with_capability(
            &state,
            &auth,
            "GET",
            &format!("{path}/questions"),
            Value::Null,
            caps,
        )
        .await;
        for q in page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|q| q["answered"] == false)
        {
            let mut submission = json!({"question_id":q["id"],"idempotency_key":Uuid::now_v7()});
            if q["follow_along"].is_object() {
                spoken += 1;
                submission["answer"] = json!("");
                submission["follow_along_attempt_id"] = Value::Null;
            } else {
                let expected: String = sqlx::query_scalar(
                    "SELECT answer_snapshot->'answers'->>0 FROM learning_questions WHERE id=$1",
                )
                .bind(serde_json::from_value::<Uuid>(q["id"].clone()).unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
                submission["answer"] = json!(expected);
            }
            let (status, a) = task_call_with_capability(
                &state,
                &auth,
                "POST",
                &format!("{path}/answers"),
                submission,
                caps,
            )
            .await;
            assert_eq!(status, 200, "{a}");
            if a["run"]["state"] == "completed" {
                assert!(turn >= 2);
                assert_eq!(spoken, 2);
                assert_eq!(a["run"]["adaptive"]["spoken"], 0);
                return;
            }
        }
    }
    panic!("four-turn limit exceeded");
}

#[sqlx::test]
async fn adaptive_wordlist_keeps_custom_spelling_when_no_demo_exists(pool: PgPool) {
    let (state, auth, _, _, _) = equipped(&pool).await;
    let (status,list)=call(&state,&auth,"POST","/api/v1/me/wordlists",
        json!({"idempotency_key":Uuid::now_v7(),"name":"自定义词","items":[{"item_id":Uuid::now_v7(),"custom_word":{"word":"sun","definition":"太阳"},"private_note":""}]})).await;
    assert_eq!(status, 200, "{list}");
    let mut body = json!({"task_type":"longterm","wordlist_ids":[list["id"]],"schedule":null,"daily_question_count":null,
        "practice_mode":"adaptive_v1","follow_along_mode":"mixed_v1"});
    for (mode, expected) in [("mixed_v1", true), ("only_v1", false)] {
        body["follow_along_mode"] = json!(mode);
        let (status, p) = task_call_with_capability(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-plans/preview",
            body.clone(),
            ",adaptive-wordlist-v1",
        )
        .await;
        assert_eq!(status, 200, "{p}");
        assert_eq!(p["can_create"], expected, "{p}");
    }
}

#[sqlx::test]
async fn class_v2_follow_along_minimum_requires_an_accepted_recording(pool: PgPool) {
    use wordlists_support::classroom::{assignment_v2, versioned};
    let (state, learner, list, _, _) = equipped(&pool).await;
    tsz_rust::lexicon_next::backfill_learning_publications(&pool)
        .await
        .unwrap();
    publish_list(&pool, list).await;
    let (task, work) = assignment_v2(
        &state,
        &learner,
        &[json!(list)],
        &["follow_along"],
        json!({"follow_along":2}),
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
    assert_eq!(turn["question"]["can_skip"], false);
    let id = turn["question"]["id"].as_str().unwrap();
    let path = format!("{work}/questions/{id}/follow-along/audio");
    assert_eq!(
        versioned(&state, &learner, "GET", &path, Value::Null, "v1")
            .await
            .0,
        409
    );
    assert_eq!(
        versioned(&state, &learner, "GET", &path, Value::Null, "v2")
            .await
            .0,
        200
    );
    let submission =
        json!({"question_id":id,"answer":"","skip":true,"idempotency_key":Uuid::now_v7()});
    let path = format!("{work}/answers");
    let (status, body) = versioned(&state, &learner, "POST", &path, submission.clone(), "v2").await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM class_answers")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query(
        "UPDATE class_tasks SET minimum_counts='{\"follow_along\":1}'::jsonb WHERE id=$1::uuid",
    )
    .bind(&task)
    .execute(&pool)
    .await
    .unwrap();
    let (_, turn) = versioned(
        &state,
        &learner,
        "GET",
        &format!("{work}/next"),
        Value::Null,
        "v2",
    )
    .await;
    assert_eq!(turn["question"]["can_skip"], true);
    for _ in 0..2 {
        let (status, body) =
            versioned(&state, &learner, "POST", &path, submission.clone(), "v2").await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["skipped"], true);
        assert_eq!(body["graded"], false);
    }
    let (_, turn) = versioned(
        &state,
        &learner,
        "GET",
        &format!("{work}/next"),
        Value::Null,
        "v2",
    )
    .await;
    assert_eq!(turn["question"]["can_skip"], false);
    assert_eq!(turn["work"]["progress"]["answered"], 1);
    assert_eq!(turn["work"]["progress"]["graded"], 0);
}

#[sqlx::test]
async fn pre_a1_follow_along_limits_both_senses_and_definitions(pool: PgPool) {
    sqlx::query("UPDATE pre_a1_controls SET editing=true,publishing=true")
        .execute(&pool)
        .await
        .unwrap();
    let (state, auth, list, _, _) = equipped_with_draft(&pool, |draft| {
        draft["senses"][0]["level"] = json!("Pre-A1");
        draft["senses"][0]["definitions"][0]["level"] = json!("Pre-A1");
        draft["senses"][1]["definitions"][0]["level"] = json!("Pre-A1");
    })
    .await;
    sqlx::query("UPDATE student_profiles SET cefr_level='Pre-A1' WHERE user_id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let path = format!("/api/v1/me/wordlists/{list}/follow-along");
    let (status, preview) = call(&state, &auth, "GET", &path, Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(preview["eligible_count"], 1);
    let (status, run) = call(
        &state,
        &auth,
        "POST",
        &path,
        json!({"operation_id":Uuid::now_v7()}),
    )
    .await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["total_count"], 1);
    assert_eq!(
        run["current_question"]["meanings"],
        json!([{"text":"测试中文","cefr":"Pre-A1"}])
    );
}
