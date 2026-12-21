mod account_deletion_support;
mod learning_tasks_support;
#[path = "question_bank_handler/private_reviews.rs"]
mod private_reviews;
#[path = "question_bank_handler/structured_context.rs"]
mod structured_context;
#[path = "question_bank_handler/structured_hints.rs"]
mod structured_hints;
mod wordlists_support;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use tsz_rust::{auth::extract::AuthUser, state::AppState};
use uuid::Uuid;
struct Fixture {
    state: AppState,
    auth: AuthUser,
    list: Uuid,
    entries: Vec<Uuid>,
}
async fn fixture(pool: &PgPool) -> Fixture {
    let (state, auth) = account_deletion_support::setup_bound(pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(auth.subject)
    .execute(pool)
    .await
    .unwrap();
    let mut entries = vec![];
    for (i, (label, gloss)) in [
        ("apple", "苹果"),
        ("banana", "香蕉"),
        ("orange", "橙子"),
        ("tomato", "番茄"),
    ]
    .into_iter()
    .enumerate()
    {
        entries.push(
            wordlists_support::next::published_entry_with_alias(
                pool,
                label,
                &[gloss],
                Some(&format!("alternate{i}")),
            )
            .await,
        );
    }
    let (status, list) = account_deletion_support::call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&entries[..1]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let list = serde_json::from_value(list["id"].clone()).unwrap();
    seed_semantics(pool).await;
    Fixture {
        state,
        auth,
        list,
        entries,
    }
}
async fn seed_semantics(pool: &PgPool) {
    let dataset:i64=sqlx::query_scalar("INSERT INTO dictionary.datasets(version,source_name,source_version,rules_version,terms_sha256,regions_sha256,status) VALUES('choice-fixture','Kaikki','fixture','fixture','hash','hash','active') RETURNING id").fetch_one(pool).await.unwrap();
    for (i, (word, zh, gloss)) in [
        ("apple", "苹果", "crisp red orchard fruit"),
        ("banana", "香蕉", "curved yellow edible fruit"),
        ("orange", "橙子", "citrus juicy round fruit"),
        ("tomato", "番茄", "red savoury salad fruit"),
    ]
    .iter()
    .enumerate()
    {
        for spelling in [word.to_string(), format!("alternate{i}")] {
            let sense = json!([{"id":format!("{word}-fruit"),"glosses":[gloss],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":zh}]}]);
            sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) VALUES($1,$2,$2,'noun',$3,'owned-fixture')").bind(dataset).bind(spelling).bind(sense).execute(pool).await.unwrap();
        }
    }
}
async fn call(f: &Fixture, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    call_with_capabilities(
        f,
        method,
        path,
        body,
        "choice-v1,mastery-v1,wordlist-spelling-v1",
    )
    .await
}
async fn call_with_capabilities(
    f: &Fixture,
    method: &str,
    path: &str,
    body: Value,
    capabilities: &str,
) -> (StatusCode, Value) {
    let token = f
        .state
        .token_manager
        .generate_with_version(f.auth.subject, "student", 0)
        .unwrap();
    let response = tsz_rust::router(f.state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header("X-TSZ-Learning-Capabilities", capabilities)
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
fn preview(f: &Fixture) -> Value {
    json!({"task_type":"daily","wordlist_ids":[f.list],"daily_question_count":1,"schedule":null,"question_type":"choice_zh_to_en"})
}
async fn plan(f: &Fixture) -> Value {
    let previewed = call(f, "POST", "/api/v1/me/learning-plans/preview", preview(f)).await;
    assert_eq!(previewed.0, 200, "{}", previewed.1);
    assert_eq!(previewed.1["can_create"], true, "{}", previewed.1);
    let mut body = preview(f);
    body["preview_fingerprint"] = previewed.1["preview_fingerprint"].clone();
    body["name"] = json!("按需单选");
    body["idempotency_key"] = json!(Uuid::now_v7());
    let r = call(f, "POST", "/api/v1/me/learning-plans", body).await;
    assert_eq!(r.0, 200, "{}", r.1);
    r.1
}
async fn open(f: &Fixture, p: &Value) -> Value {
    let r=call(f,"POST",&format!("/api/v1/me/learning-plans/{}/runs",p["task"]["id"].as_str().unwrap()),json!({"idempotency_key":Uuid::now_v7(),"expected_revision":p["task"]["revision"],"after_run_id":null})).await;
    assert_eq!(r.0, 200, "{}", r.1);
    r.1
}
async fn questions(f: &Fixture, r: &Value) -> Value {
    let r = call(
        f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            r["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(r.0, 200, "{}", r.1);
    r.1
}
async fn publish_form_recording(pool: &PgPool, f: &mut Fixture) -> (Uuid, Uuid) {
    use std::{sync::Arc, time::Duration};
    use tsz_rust::platform::storage::{
        MemoryAdapter, ObjectContentType, ObjectKey, PutOptions, StoragePolicy, StoragePrivacy,
        StorageRegistry, StorageSpace,
    };
    use wordlists_support::next::command;

    let actor = wordlists_support::admin(pool).await;
    let store = MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(StoragePrivacy::Private, 1024, Duration::from_secs(60), None).unwrap(),
    );
    f.state.object_storage = StorageRegistry::from_stores([Arc::clone(&store)]).unwrap();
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
    let metadata: Value = sqlx::query_scalar("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,'en-GB','female','fixture.mp3',$3) RETURNING jsonb_build_object('id',id,'locale',locale,'gender',gender,'content_type',content_type,'size_bytes',size_bytes,'original_name',original_name,'created_at',created_at,'is_default',true)")
        .bind(asset).bind(key).bind(actor).fetch_one(pool).await.unwrap();
    let path = format!("/entries/{}", f.entries[0]);
    let status = command(
        &f.state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    let mut current = command(&f.state, actor, "GET", &path, Value::Null).await;
    current["draft"]["form_editor"]["contents"][0]["regional_variants"]["uk"]["pronunciations"]
        [0]["audio_assets"] = json!([metadata]);
    let grammar = Uuid::now_v7();
    current["draft"]["grammar_structures"] = json!([{"id":grammar,"part_of_speech":"noun","sub_pos":current["draft"]["senses"][0]["sub_pos"],"variants":[{"id":Uuid::now_v7(),"locale":"en","content":{"version":2,"text":"an apple","annotations":[]}}]}]);
    for d in current["draft"]["senses"][0]["definitions"]
        .as_array_mut()
        .unwrap()
    {
        d.as_object_mut().unwrap().remove("grammar_unbound");
        d["grammar_structure_id"] = json!(grammar);
    }
    let sentence_id = Uuid::now_v7();
    current["draft"]["senses"][0]["sentence_ids"] = json!([sentence_id]);
    let saved = command(
        &f.state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":current["revision"],"draft":current["draft"],"sentence_changes":[{
            "id":sentence_id,"target_locale":"en-GB","medium_locale":"zh-Hans",
            "variant":{"id":Uuid::now_v7(),"locale":"en-GB","level":"A1",
                "content":{"version":2,"text":"I have an apple.","annotations":[]},
                "translations":[{"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency",
                    "content":{"version":2,"text":"我有一个苹果。","annotations":[]}}]}
        }]}),
    )
    .await;
    let base = json!({"base_revision":saved["revision"],"base_lifecycle_revision":status["lifecycle_revision"]});
    let preview = command(
        &f.state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        base.clone(),
    )
    .await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    let publication = command(&f.state, actor, "POST", &format!("{path}/publications"), json!({"request_id":Uuid::now_v7(),"base_revision":base["base_revision"],"base_lifecycle_revision":base["base_lifecycle_revision"],"preview_token":preview["preview_token"]})).await;
    (
        Uuid::parse_str(publication["id"].as_str().unwrap()).unwrap(),
        asset,
    )
}

#[sqlx::test]
async fn choice_explanation_and_meaning_options_are_revealed_only_after_grading(pool: PgPool) {
    const LEGACY: &str = "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,handwriting-v1";
    const REVERSE: &str = "practice-display-v1,choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,handwriting-v1,choice-en-to-zh-v1";
    let mut f = fixture(&pool).await;
    let (publication, asset) = publish_form_recording(&pool, &mut f).await;
    let legacy = call_with_capabilities(
        &f,
        "GET",
        "/api/v1/me/learning-capabilities",
        Value::Null,
        LEGACY,
    )
    .await;
    assert_eq!(legacy.0, 200);
    assert!(
        !legacy.1["question_types"]
            .as_array()
            .unwrap()
            .contains(&json!("choice_en_to_zh"))
    );
    let modern = call_with_capabilities(
        &f,
        "GET",
        "/api/v1/me/learning-capabilities",
        Value::Null,
        REVERSE,
    )
    .await;
    assert_eq!(modern.0, 200);
    assert!(
        modern.1["question_types"]
            .as_array()
            .unwrap()
            .contains(&json!("choice_en_to_zh"))
    );

    let mut body = preview(&f);
    body["question_type"] = json!("choice_en_to_zh");
    body["choice_policy"] = json!("strict_tiered_v1");
    let prepared = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
        REVERSE,
    )
    .await;
    assert_eq!(prepared.0, 200, "{}", prepared.1);
    assert_eq!(prepared.1["can_create"], true, "{}", prepared.1);
    body["preview_fingerprint"] = prepared.1["preview_fingerprint"].clone();
    body["name"] = json!("看英文选释义");
    body["idempotency_key"] = json!(Uuid::now_v7());
    let created =
        call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", body, REVERSE).await;
    assert_eq!(created.0, 200, "{}", created.1);
    let task = created.1["task"]["id"].as_str().unwrap();
    let listed =
        call_with_capabilities(&f, "GET", "/api/v1/me/learning-plans", Value::Null, LEGACY).await;
    assert_eq!(listed.0, 200, "{}", listed.1);
    assert!(listed.1["items"].as_array().unwrap().is_empty());
    let run = call_with_capabilities(&f, "POST", &format!("/api/v1/me/learning-plans/{task}/runs"), json!({"idempotency_key":Uuid::now_v7(),"expected_revision":created.1["task"]["revision"],"after_run_id":null}), REVERSE).await;
    assert_eq!(run.0, 200, "{}", run.1);
    let run_id = run.1["id"].as_str().unwrap();
    let path = format!("/api/v1/me/learning-runs/{run_id}/questions");
    let denied = call_with_capabilities(&f, "GET", &path, Value::Null, LEGACY).await;
    assert_eq!(denied.0, 409, "{}", denied.1);

    let questions = call_with_capabilities(&f, "GET", &path, Value::Null, REVERSE).await;
    assert_eq!(questions.0, 200, "{}", questions.1);
    let question = &questions.1["items"][0];
    assert!(question["prompt"].is_null());
    assert!(question["feedback"].is_null());
    assert!(question.get("options").is_none());
    assert_eq!(question["meaning_choice"]["spelling"], "apple");
    let old = call_with_capabilities(
        &f,
        "GET",
        &path,
        Value::Null,
        REVERSE.trim_start_matches("practice-display-v1,"),
    )
    .await;
    assert!(
        old.1["items"][0]["meaning_choice"]["options"][0]
            .get("pos_label")
            .is_none()
    );
    assert!(old.1["items"][0]["meaning_choice"].get("usage").is_none());
    assert_eq!(question["meaning_choice"]["usage"]["text"], "an apple");
    assert_eq!(question["meaning_choice"]["usage"]["highlight_start"], 3);
    let options = question["meaning_choice"]["options"].as_array().unwrap();
    assert!(
        options.iter().all(|o| o["pos_label"]
            .as_str()
            .is_some_and(|label| label.contains("名词"))),
        "{options:?}"
    );
    let mut labels: Vec<_> = options
        .iter()
        .map(|o| o["definition"].as_str().unwrap())
        .collect();
    labels.sort_unstable();
    assert_eq!(labels, ["橙子", "番茄", "苹果", "香蕉"]);
    assert!(
        options
            .iter()
            .all(|option| option.get("spelling").is_none())
    );
    assert_eq!(
        call_with_capabilities(&f, "GET", &path, Value::Null, REVERSE)
            .await
            .1,
        questions.1
    );

    let question_id = question["id"].as_str().unwrap();
    let explanation_path = format!("{path}/{question_id}/choice-explanation");
    let before = call_with_capabilities(&f, "GET", &explanation_path, Value::Null, REVERSE).await;
    let audio_path = format!("{path}/{question_id}/audio?accent=uk");
    let audio = call_with_capabilities(&f, "GET", &audio_path, Value::Null, REVERSE).await;
    assert_eq!(audio.0, 200, "{}", audio.1);
    assert_eq!(audio.1["audio"]["publication_id"], json!(publication));
    assert_eq!(audio.1["audio"]["asset_id"], json!(asset));
    assert!(audio.1["audio"]["url"].as_str().is_some());
    let other_accent = call_with_capabilities(
        &f,
        "GET",
        &format!("{path}/{question_id}/audio?accent=us"),
        Value::Null,
        REVERSE,
    )
    .await;
    assert_eq!(other_accent.0, 200, "{}", other_accent.1);
    assert!(other_accent.1["audio"].is_null());
    let correct = options.iter().find(|o| o["definition"] == "苹果").unwrap();
    let receipt = call_with_capabilities(
        &f,
        "POST",
        &format!("/api/v1/me/learning-runs/{run_id}/answers"),
        learning_tasks_support::answer_body(question, correct["option_id"].as_str().unwrap()),
        REVERSE,
    )
    .await;
    assert_eq!(receipt.0, 200, "{}", receipt.1);
    assert_eq!(receipt.1["is_correct"], true);
    assert_eq!(
        receipt.1["question"]["feedback"]["correct_option_id"],
        correct["option_id"]
    );
    assert_eq!(
        receipt.1["question"]["feedback"]["accepted_answers"],
        json!(["苹果"])
    );
    let (status, details) =
        call_with_capabilities(&f, "GET", &explanation_path, Value::Null, REVERSE).await;
    assert_eq!(status, 200, "{details}");
    assert_eq!(before.0, 403);
    assert!(
        modern.1["practice_features"]
            .as_array()
            .unwrap()
            .contains(&json!("choice_explanation_v1"))
    );
    assert_eq!(details["question_id"], question_id);
    assert_eq!(
        details["example"],
        json!({"text":"I have an apple.","translation":"我有一个苹果。","highlight_start":10,"highlight_end":15})
    );
    let rows = details["options"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for (row, option) in rows.iter().zip(options) {
        let word = match option["definition"].as_str().unwrap() {
            "苹果" => "apple",
            "香蕉" => "banana",
            "橙子" => "orange",
            "番茄" => "tomato",
            _ => unreachable!(),
        };
        assert_eq!(
            *row,
            json!({"option_id":option["option_id"],"spelling":word,"definition":option["definition"]})
        );
    }
    assert_eq!(
        call_with_capabilities(&f, "GET", &explanation_path, Value::Null, REVERSE)
            .await
            .1,
        details
    );
    wordlists_support::next::set_archived(&pool, f.entries[0], true).await;
    assert_eq!(
        call_with_capabilities(&f, "GET", &explanation_path, Value::Null, REVERSE)
            .await
            .0,
        404
    );
}

#[sqlx::test]
async fn choice_explanation_is_scoped_to_the_attempt_and_the_learner(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let entries = f.entries.clone();
    fixture_list(&mut f, &entries).await;
    let run = open(&f, &mastery_plan(&f, "longterm", true, 20).await).await;
    let base = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let mut first: Option<(String, Value)> = None;
    for i in 0..5 {
        let page = questions(&f, &run).await;
        let q = &page["items"][i];
        let path = format!(
            "{base}/questions/{}/choice-explanation",
            q["id"].as_str().unwrap()
        );
        let result = call(
            &f,
            "POST",
            &format!("{base}/answers"),
            learning_tasks_support::answer_body(q, "不确定"),
        )
        .await;
        assert_eq!(result.0, 200, "{}", result.1);
        if i != 0 && i != 4 {
            continue;
        }
        let (status, details) = call(&f, "GET", &path, Value::Null).await;
        assert_eq!(status, 200, "{details}");
        assert!(details.get("example").is_none());
        for (opt, row) in q["options"]
            .as_array()
            .unwrap()
            .iter()
            .zip(details["options"].as_array().unwrap())
        {
            assert_eq!(opt["option_id"], row["option_id"]);
            assert_eq!(opt["spelling"], row["spelling"]);
        }
        if let Some((old_path, old)) = &first {
            assert_eq!(q["practice_kind"], "retry");
            assert_ne!(old, &details);
            assert_eq!(call(&f, "GET", old_path, Value::Null).await.1, *old);
        } else {
            first = Some((path, details));
        }
    }
    let (_, another) = account_deletion_support::setup_bound(&pool).await;
    f.auth = another;
    assert_eq!(call(&f, "GET", &first.unwrap().0, Value::Null).await.0, 404);
}

async fn assert_spelling_fallback(f: &Fixture) {
    let p = plan(f).await;
    let run = open(f, &p).await;
    let page = questions(f, &run).await;
    let items = page["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert!(
        items
            .iter()
            .all(|q| q["content_available"] == true && q.get("options").is_none())
    );
}
#[sqlx::test]
async fn choice_projection_accepts_identified_note_only_translations(pool: PgPool) {
    let note = json!({"glosses":["a cry of distress"],"translations":[
        {"code":"nan-hbl","lang":"Chinese","note":"救我 (kiù góa, literally rescue me)","tags":["Hokkien"],"sense":"cry of distress"}
    ]});
    let supported: bool = sqlx::query_scalar("SELECT dictionary.choice_supported($1)")
        .bind(note)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        supported,
        "recognized non-lexical translation notes must not invalidate every sense"
    );
    let unknown: bool = sqlx::query_scalar("SELECT dictionary.choice_supported($1)")
        .bind(json!({"glosses":["unknown"],"translations":[{"code":"zh","unexpected":"帮助"}]}))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !unknown,
        "unknown lexical structures must still fail closed"
    );
    let chinese_note: bool = sqlx::query_scalar("SELECT dictionary.choice_supported($1)")
        .bind(json!({"glosses":["assistance"],"translations":[{"code":"zh","note":"帮助"}]}))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !chinese_note,
        "Chinese lexical information must not be discarded as a note"
    );
}

async fn strict_call(f: &Fixture, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    call_with_capabilities(
        f,
        method,
        path,
        body,
        "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1",
    )
    .await
}
async fn strict_plan(f: &Fixture) -> Value {
    let mut body = preview(f);
    body["choice_policy"] = json!("strict_tiered_v1");
    let p = strict_call(f, "POST", "/api/v1/me/learning-plans/preview", body.clone()).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["eligible_count"], 1, "{}", p.1);
    assert_eq!(p.1["choice"]["unavailable_count"], 0, "{}", p.1);
    body["name"] = json!("严格单选");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let p = strict_call(f, "POST", "/api/v1/me/learning-plans", body).await;
    assert_eq!(p.0, 200, "{}", p.1);
    p.1
}
#[sqlx::test]
async fn configured_mixed_practice_uses_tiered_choices_and_records_actual_skills(pool: PgPool) {
    const CAPS: &str =
        "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1";
    let mut f = fixture(&pool).await;
    f.state.learning_memory_enabled = true;
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled) VALUES($1,true)")
        .bind(f.auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE dictionary.entry_contents SET senses=(SELECT jsonb_agg(s-'hypernyms') FROM jsonb_array_elements(senses)s)").execute(&pool).await.unwrap();
    let spelling = wordlists_support::next::published_entry(&pool, "teach", &["教；教授"]).await;
    let target = f.entries[0];
    fixture_list(&mut f, &[target, spelling]).await;
    let mut input = json!({"question_type":"choice_zh_to_en","choice_policy":"mixed_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
    let preview_input = input.clone();
    let preview = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        CAPS,
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 2);
    input["reuse_active"] = json!(true);
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("安全单选与真实拼写");
    input["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let plan =
        call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input.clone(), CAPS).await;
    assert_eq!(plan.0, 200, "{}", plan.1);
    assert_eq!(
        plan.1["question_types"],
        json!(["spelling_zh_to_en", "choice_zh_to_en"])
    );
    sqlx::query("UPDATE lexicon_next.entries SET status='archived',lifecycle_revision=lifecycle_revision+1 WHERE id=$1")
        .bind(f.entries[1])
        .execute(&pool)
        .await
        .unwrap();
    let changed = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview_input,
        CAPS,
    )
    .await;
    assert_eq!(changed.0, 200, "{}", changed.1);
    assert_eq!(changed.1["eligible_count"], 2);
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = changed.1["preview_fingerprint"].clone();
    let reused =
        call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input.clone(), CAPS).await;
    assert_eq!(reused.0, 200, "{}", reused.1);
    assert_eq!(
        reused.1["task"]["id"], plan.1["task"]["id"],
        "Changing distractors must not reset the learning scope"
    );
    wordlists_support::next::set_archived(&pool, f.entries[1], false).await;
    let replay = call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input, CAPS).await;
    assert_eq!(replay.0, 200, "{}", replay.1);
    assert_eq!(replay.1["task"]["id"], plan.1["task"]["id"]);
    let path = format!(
        "/api/v1/me/learning-plans/{}",
        plan.1["task"]["id"].as_str().unwrap()
    );
    assert_eq!(call(&f, "GET", &path, Value::Null).await.0, 409);
    let old_list = call(&f, "GET", "/api/v1/me/learning-plans", Value::Null).await;
    assert_eq!(old_list.0, 200);
    assert_eq!(old_list.1["pagination"]["total"], 0);
    let opened = call_with_capabilities(
        &f,
        "POST",
        &format!("{path}/runs"),
        learning_tasks_support::start_body(None),
        CAPS,
    )
    .await;
    assert_eq!(opened.0, 200, "{}", opened.1);
    let run = opened.1;
    let run_id: Uuid = run["id"].as_str().unwrap().parse().unwrap();
    let question_path = format!("/api/v1/me/learning-runs/{run_id}/questions");
    let mut types = Vec::new();
    for _ in 0..2 {
        let page = call_with_capabilities(&f, "GET", &question_path, Value::Null, CAPS).await;
        let question = page.1["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["answered"] == false)
            .unwrap();
        let choice = question.get("options").is_some();
        let ink = json!({"strokes":[[{"x":10,"y":10,"t":0},{"x":15,"y":25,"t":42}]]});
        let ink_path = format!(
            "{question_path}/{}/handwriting",
            question["id"].as_str().unwrap()
        );
        let recognition = call_with_capabilities(&f, "POST", &ink_path, ink, CAPS).await;
        // This fixture has no recognizer. Only its spelling question may reach that check.
        assert_eq!(
            recognition.0,
            if choice { 409 } else { 503 },
            "{}",
            recognition.1
        );
        let answer = if choice {
            assert_eq!(question["options"].as_array().unwrap().len(), 4);
            let metadata: Value = sqlx::query_scalar(
                "SELECT answer_snapshot->'choice' FROM learning_questions WHERE id=$1",
            )
            .bind(question["id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(metadata["strategy_version"], "tiered_v1");
            assert_eq!(
                metadata["supplemental_entries"].as_array().unwrap().len(),
                3
            );
            metadata["correct_option_id"].as_str().unwrap().to_owned()
        } else {
            assert_eq!(question["prompt"]["definition"], "教；教授");
            "teach".into()
        };
        types.push(choice);
        let answered = call_with_capabilities(
            &f,
            "POST",
            &format!("/api/v1/me/learning-runs/{run_id}/answers"),
            learning_tasks_support::answer_body(question, &answer),
            CAPS,
        )
        .await;
        assert_eq!(answered.0, 200, "{}", answered.1);
        assert_eq!(answered.1["is_correct"], true);
    }
    assert_eq!(types, vec![true, false]);
    let grades: Vec<(String, i64)> = sqlx::query_as("SELECT grading_version,count(*) FROM learning_answers WHERE run_id=$1 GROUP BY grading_version ORDER BY grading_version").bind(run_id).fetch_all(&pool).await.unwrap();
    assert_eq!(
        grades,
        vec![("choice_id_v1".into(), 1), ("spelling_exact_v1".into(), 1)]
    );
    let memories: Vec<Uuid> = sqlx::query_scalar("SELECT entry_id FROM learning_memories")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(memories, vec![spelling]);
    assert!(
        sqlx::raw_sql(include_str!(
            "../migrations/20261102010000_practice_configuration.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_answers WHERE run_id=$1")
            .bind(run_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
}
const DIRECT_CHOICE_CAPS: &str = "choice-v1,choice-en-to-zh-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1";

async fn prepare_direct_choice(f: &Fixture) -> Value {
    let mut input = json!({"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
    let (status, preview) = call_with_capabilities(
        f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["eligible_count"], 1);
    input["reuse_active"] = json!(true);
    input["name"] = json!("单选直练");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    input
}

#[sqlx::test]
async fn repeated_choice_preview_reuses_only_current_sources(pool: PgPool) {
    let f = fixture(&pool).await;
    let input = json!({"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
    let preview = || {
        call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            input.clone(),
            DIRECT_CHOICE_CAPS,
        )
    };
    let (status, first) = preview().await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["eligible_count"], 1);
    let mut locked = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_choice_candidates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *locked)
        .await
        .unwrap();
    let repeated = tokio::time::timeout(std::time::Duration::from_secs(2), preview()).await;
    locked.rollback().await.unwrap();
    let (status, second) =
        repeated.expect("a fresh preview should not repeat the candidate search");
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["preview_fingerprint"], first["preview_fingerprint"]);
    assert_eq!(second["eligible_count"], first["eligible_count"]);
    let (status, diagnostics) = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        &format!("{DIRECT_CHOICE_CAPS},practice-readiness-v1"),
    )
    .await;
    assert_eq!(status, 200, "{diagnostics}");
    assert!(diagnostics["practice_readiness"].is_array());
    let (status, plain) = preview().await;
    assert_eq!(status, 200, "{plain}");
    assert!(plain.get("practice_readiness").is_none());
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let (status, changed) = preview().await;
    assert_eq!(status, 200, "{changed}");
    assert_ne!(changed["preview_fingerprint"], first["preview_fingerprint"]);
}

#[sqlx::test]
async fn direct_choice_creation_reuses_preview_without_searching_distractors(pool: PgPool) {
    let f = fixture(&pool).await;
    let mut input = prepare_direct_choice(&f).await;
    // Cached creation can lock known sources without searching the candidate index.
    let mut locked = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_choice_candidates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *locked)
        .await
        .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans",
            input.clone(),
            DIRECT_CHOICE_CAPS,
        ),
    )
    .await;
    locked.rollback().await.unwrap();
    let (status, plan) = result.expect("create must not repeat the candidate search");
    assert_eq!(status, 200, "{plan}");

    // Revoking a distractor changes the preview even though the list itself is unchanged.
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    input["idempotency_key"] = json!(Uuid::now_v7());
    let (status, problem) = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans",
        input,
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 409, "{problem}");
}

#[sqlx::test]
async fn direct_choice_first_batch_reuses_the_draw_and_freezes_four_options(pool: PgPool) {
    let f = fixture(&pool).await;
    let input = prepare_direct_choice(&f).await;
    let (status, plan) = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans",
        input,
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{plan}");
    // A repeat preview between creation and start must preserve the cycle's draw.
    prepare_direct_choice(&f).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let request = learning_tasks_support::start_body(None);
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_choice_candidates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    // A newly issued batch cannot have any hint history. An unrelated
    // writer on that table should not delay delivery of the first page.
    sqlx::query("LOCK TABLE learning_question_spelling_hints IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let opened = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        call_with_capabilities(&f, "POST", &path, request.clone(), DIRECT_CHOICE_CAPS),
    )
    .await;
    gate.rollback().await.unwrap();
    let (status, run) =
        opened.expect("first batch must not search the catalogue or read hint history");
    assert_eq!(status, 200, "{run}");
    let run_id = run["id"].as_str().unwrap();
    let query = format!("{}/{run_id}/questions", "/api/v1/me/learning-runs");
    let (status, page) =
        call_with_capabilities(&f, "GET", &query, Value::Null, DIRECT_CHOICE_CAPS).await;
    assert_eq!(status, 200, "{page}");
    let options = page["items"][0]["meaning_choice"]["options"]
        .as_array()
        .unwrap();
    assert_eq!(options.len(), 4);
    assert!(options.iter().all(|o| {
        o["option_id"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
    }));
    let replay = call_with_capabilities(&f, "POST", &path, request, DIRECT_CHOICE_CAPS).await;
    assert_eq!(replay.1["id"], run["id"]);
    assert_eq!(
        call_with_capabilities(&f, "GET", &query, Value::Null, DIRECT_CHOICE_CAPS)
            .await
            .1,
        page
    );
}

async fn public_draw_only(pool: &PgPool) -> (Fixture, String) {
    let mut f = fixture(pool).await;
    let input = prepare_direct_choice(&f).await;
    let (status, plan) = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans",
        input,
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{plan}");
    // Another API process has only a different learner's preview on another list.
    let (state, auth) = account_deletion_support::setup_bound(pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(auth.subject)
    .execute(pool)
    .await
    .unwrap();
    let (status, list) = account_deletion_support::call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&f.entries[..1]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    let other = Fixture {
        state,
        auth,
        list: serde_json::from_value(list["id"].clone()).unwrap(),
        entries: f.entries.clone(),
    };
    prepare_direct_choice(&other).await;
    f.state = other.state;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );

    (f, path)
}

#[sqlx::test]
async fn direct_choice_first_batch_discards_public_draw_after_dictionary_edit(pool: PgPool) {
    let (mut f, path) = public_draw_only(&pool).await;
    f.state = AppState::for_test(pool.clone());
    sqlx::query("UPDATE dictionary.entry_contents SET senses='[]' WHERE normalized_term='tomato'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, problem) = call_with_capabilities(
        &f,
        "POST",
        &path,
        learning_tasks_support::start_body(None),
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_runs")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test]
async fn direct_choice_empty_material_recovers_once_on_concurrent_retry(pool: PgPool) {
    let (mut f, path) = public_draw_only(&pool).await;
    f.state = AppState::for_test(pool.clone());
    let deleted = sqlx::query("DELETE FROM learning_source.public_choice_draws")
        .execute(&pool)
        .await
        .unwrap();
    assert!(deleted.rows_affected() > 0);
    let body = learning_tasks_support::start_body(None);
    let start = || call_with_capabilities(&f, "POST", &path, body.clone(), DIRECT_CHOICE_CAPS);
    let ((a, first), (b, retry)) = tokio::join!(start(), start());
    assert_eq!(a, 200, "{first}");
    assert_eq!(b, 200, "{retry}");
    assert_eq!(first["id"], retry["id"]);
    let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM learning_runs),count(*) FROM learning_source.public_choice_draws").fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (1, 1));
}

#[sqlx::test]
async fn direct_choice_first_batch_survives_restart(pool: PgPool) {
    let (mut f, path) = public_draw_only(&pool).await;
    f.state = AppState::for_test(pool.clone());
    assert_no_index_scan(&pool, &f, &path).await;
}

#[sqlx::test]
async fn direct_choice_first_batch_reuses_public_draw_without_personal_cycle(pool: PgPool) {
    let (f, path) = public_draw_only(&pool).await;
    assert_no_index_scan(&pool, &f, &path).await;
}

async fn assert_no_index_scan(pool: &PgPool, f: &Fixture, path: &str) {
    let mut guard = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_choice_candidates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *guard)
        .await
        .unwrap();
    let opened = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        call_with_capabilities(
            f,
            "POST",
            path,
            learning_tasks_support::start_body(None),
            &format!("{DIRECT_CHOICE_CAPS},start-page-v1"),
        ),
    )
    .await;
    guard.rollback().await.unwrap();
    let (status, run) = opened.expect("public draw must survive loss of per-cycle cache");
    assert_eq!(status, 200, "{run}");
    assert_eq!(
        run["initial_questions"]["items"][0]["meaning_choice"]["options"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[sqlx::test]
async fn direct_choice_first_batch_rechecks_withdrawals_before_opening(pool: PgPool) {
    let f = fixture(&pool).await;
    let input = prepare_direct_choice(&f).await;
    let (status, plan) = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans",
        input,
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{plan}");
    let id: Uuid = plan["task"]["id"].as_str().unwrap().parse().unwrap();
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let (status, problem) = call_with_capabilities(
        &f,
        "POST",
        &format!("/api/v1/me/learning-plans/{id}/runs"),
        learning_tasks_support::start_body(None),
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 409, "{problem}");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_runs WHERE task_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test]
async fn direct_choice_first_batch_discards_the_draw_when_dictionary_evidence_changes(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let input = prepare_direct_choice(&f).await;
    let (status, plan) = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans",
        input,
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{plan}");
    let id = plan["task"]["id"].as_str().unwrap();
    // The publication is unchanged, so a publication-only check would miss this.
    sqlx::query("UPDATE dictionary.entry_contents SET senses='[]' WHERE normalized_term='tomato'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, problem) = call_with_capabilities(
        &f,
        "POST",
        &format!("/api/v1/me/learning-plans/{id}/runs"),
        learning_tasks_support::start_body(None),
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 409, "{problem}");
}

#[sqlx::test]
async fn direct_choice_creation_keeps_cached_distractors_locked_until_commit(pool: PgPool) {
    use std::time::Duration;
    let f = fixture(&pool).await;
    let distractor = f.entries[1];
    let input = prepare_direct_choice(&f).await;
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_cycle_units IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let create = tokio::spawn(async move {
        call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans",
            input,
            DIRECT_CHOICE_CAPS,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let writing: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'INSERT INTO learning_cycle_units%')",
            ).fetch_one(&pool).await.unwrap();
            if writing { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("create reached cycle persistence");

    let mut publisher = pool.begin().await.unwrap();
    let lock = sqlx::query("SELECT id FROM lexicon_next.entries WHERE id=$1 FOR UPDATE NOWAIT")
        .bind(distractor)
        .fetch_one(&mut *publisher)
        .await;
    publisher.rollback().await.unwrap();
    gate.rollback().await.unwrap();
    let (status, plan) = create.await.unwrap();
    assert_eq!(status, 200, "{plan}");
    assert_eq!(
        lock.err()
            .and_then(|e| e
                .as_database_error()
                .and_then(|e| e.code().map(|c| c.into_owned())))
            .as_deref(),
        Some("55P03"),
        "the distractor must not be writable before the create commits"
    );
}

#[sqlx::test]
async fn unrelated_dictionary_semantics_writers_do_not_wait_on_cache_invalidation(pool: PgPool) {
    fixture(&pool).await;
    let mut importer = pool.begin().await.unwrap();
    sqlx::query("UPDATE dictionary.entry_contents SET senses=senses WHERE source_key='banana'")
        .execute(&mut *importer)
        .await
        .unwrap();

    let mut publisher = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout='250ms'")
        .execute(&mut *publisher)
        .await
        .unwrap();
    let result = sqlx::query(
        "SELECT dictionary.refresh_choice_semantics(dataset_id,source_key) FROM dictionary.entry_contents WHERE source_key='apple'",
    ).execute(&mut *publisher).await;
    publisher.rollback().await.unwrap();
    importer.rollback().await.unwrap();
    result.expect("cache invalidation must not serialize unrelated writers");
}

#[sqlx::test]
#[ignore = "manual latency comparison with 20 words against isolated Postgres"]
async fn direct_choice_preview_reuse_latency(pool: PgPool) {
    use std::time::Instant;
    const CAPS: &str = "choice-v1,choice-en-to-zh-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1";
    let mut f = fixture(&pool).await;
    let dataset: i64 =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status='active'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let mut entries = Vec::new();
    for (word, meaning) in [
        ("hand", "手"),
        ("head", "头部"),
        ("age", "年龄"),
        ("work", "职业活动"),
        ("face", "脸"),
        ("desk", "书桌"),
        ("number", "号码"),
        ("food", "食物"),
        ("road", "公路"),
        ("sky", "天空"),
        ("day", "一天"),
        ("story", "故事"),
        ("city", "城市"),
        ("picture", "照片"),
        ("friend", "朋友"),
        ("book", "书籍"),
        ("water", "水"),
        ("room", "房间"),
        ("time", "时刻"),
        ("name", "名字"),
    ] {
        let sense = json!([{"id":format!("{word}-test"),"glosses":[format!("ordinary meaning of {word}")],"translations":[{"code":"zh","word":meaning}]}]);
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) VALUES($1,$2,$2,'noun',$3,'isolated-benchmark')")
            .bind(dataset).bind(word).bind(sense).execute(&pool).await.unwrap();
        entries.push(wordlists_support::next::published_entry(&pool, word, &[meaning]).await);
    }
    let mut samples = [Vec::new(), Vec::new()];
    for round in 0..12 {
        fixture_list(&mut f, &entries).await;
        let mut input = json!({"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
        let (status, p) = call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            input.clone(),
            CAPS,
        )
        .await;
        assert_eq!(status, 200, "{p}");
        assert_eq!(p["eligible_count"], 20, "{p}");
        let hot = round % 2;
        if hot == 0 {
            // Separate process state forces the exact old recompute path on identical data.
            f.state = AppState::for_test(pool.clone());
        }
        input["reuse_active"] = json!(true);
        input["name"] = json!("计时样本");
        input["idempotency_key"] = json!(Uuid::now_v7());
        input["preview_fingerprint"] = p["preview_fingerprint"].clone();
        let started = Instant::now();
        let (status, plan) =
            call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input, CAPS).await;
        let created = Instant::now();
        assert_eq!(status, 200, "{plan}");
        let task = plan["task"]["id"].as_str().unwrap();
        let (status, run) = call_with_capabilities(
            &f,
            "POST",
            &format!("/api/v1/me/learning-plans/{task}/runs"),
            json!({"idempotency_key":Uuid::now_v7(),"expected_revision":1,"after_run_id":null}),
            CAPS,
        )
        .await;
        let opened = Instant::now();
        assert_eq!(status, 200, "{run}");
        let id = run["id"].as_str().unwrap();
        let (status, questions) = call_with_capabilities(
            &f,
            "GET",
            &format!("/api/v1/me/learning-runs/{id}/questions"),
            Value::Null,
            CAPS,
        )
        .await;
        let finished = Instant::now();
        assert_eq!(status, 200, "{questions}");
        let items = questions["items"].as_array().unwrap();
        assert_eq!(items.len(), 20);
        assert!(items.iter().all(|q| {
            q["meaning_choice"]["options"]
                .as_array()
                .is_some_and(|v| v.len() == 4)
        }));
        samples[hot].push(
            [
                created.duration_since(started),
                opened.duration_since(created),
                finished.duration_since(opened),
                finished.duration_since(started),
            ]
            .map(|d| d.as_secs_f64() * 1000.0),
        );
    }
    for (label, rows) in ["recompute", "reuse"].into_iter().zip(samples) {
        let medians: Vec<_> = (0..4)
            .map(|i| {
                let mut times: Vec<_> = rows.iter().map(|r| r[i]).collect();
                times.sort_by(f64::total_cmp);
                (times[2] + times[3]) / 2.0
            })
            .collect();
        println!(
            "{label} median [create, start, questions, total] ms: {medians:.1?}; samples={rows:.1?}"
        );
    }
}

#[sqlx::test]
async fn strict_choice_supplements_unrelated_safe_words_without_spelling(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("UPDATE dictionary.entry_contents SET senses=(SELECT jsonb_agg(s-'hypernyms') FROM jsonb_array_elements(senses)s)")
        .execute(&pool).await.unwrap();
    let p = strict_plan(&f).await;
    let r = open(&f, &p).await;
    let qs = questions(&f, &r).await;
    assert_eq!(qs["items"][0]["options"].as_array().unwrap().len(), 4);
    assert_eq!(questions(&f, &r).await, qs);
    let metadata: Value = sqlx::query_scalar("SELECT answer_snapshot->'choice' FROM learning_questions WHERE run_id=$1 ORDER BY position LIMIT 1")
        .bind(Uuid::parse_str(r["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(metadata["strategy_version"], "tiered_v1");
    assert_eq!(
        metadata["supplemental_entries"].as_array().unwrap().len(),
        3
    );
    assert!(qs["items"][0].get("strategy_version").is_none());
    assert!(qs["items"][0].get("correct_option_id").is_none());
}
#[sqlx::test]
async fn strict_choice_keeps_semantic_priority_and_atomically_rejects_lost_options(pool: PgPool) {
    let f = fixture(&pool).await;
    let p = strict_plan(&f).await;
    let task = Uuid::parse_str(p["task"]["id"].as_str().unwrap()).unwrap();
    let metadata: Value = sqlx::query_scalar("SELECT answer_snapshot->'choice' FROM learning_cycle_units WHERE cycle_id=(SELECT id FROM learning_cycles WHERE task_id=$1)")
        .bind(task).fetch_one(&pool).await.unwrap();
    assert!(metadata.get("supplemental_entries").is_none());
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let r = strict_call(
        &f,
        "POST",
        &format!("/api/v1/me/learning-plans/{task}/runs"),
        json!({"idempotency_key":Uuid::now_v7(),"expected_revision":1,"after_run_id":null}),
    )
    .await;
    assert_eq!(r.0, 409, "{}", r.1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_runs WHERE task_id=$1")
        .bind(task)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn strict_choice_partial_scope_requires_confirmation_and_preserves_legacy_shapes(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let item = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,1)",
    )
    .bind(f.list)
    .bind(item)
    .bind(json!({"word":"starlight","definition":"星光"}))
    .execute(&pool)
    .await
    .unwrap();
    let mut body = preview(&f);
    body["choice_policy"] = json!("strict_tiered_v1");
    let old_client = call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(old_client.0, 409);
    let p = strict_call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["choice"]["total_count"], 2);
    assert_eq!(p.1["eligible_count"], 1);
    assert_eq!(
        p.1["choice"]["unavailable_items"][0]["reason"],
        "custom_source_unsupported"
    );
    assert_eq!(
        p.1["choice"]["unavailable_items"][0]["item_id"],
        item.to_string()
    );
    body["name"] = json!("范围确认");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let rejected = strict_call(&f, "POST", "/api/v1/me/learning-plans", body.clone()).await;
    assert_eq!(rejected.0, 400, "{}", rejected.1);
    body["accept_partial_choice"] = json!(true);
    let created = strict_call(&f, "POST", "/api/v1/me/learning-plans", body.clone()).await;
    assert_eq!(created.0, 200, "{}", created.1);
    assert_eq!(created.1["current_cycle"]["total_count"], 1);
    assert_eq!(
        strict_call(&f, "POST", "/api/v1/me/learning-plans", body)
            .await
            .1["task"],
        created.1["task"]
    );
    let legacy = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(legacy.0, 200, "{}", legacy.1);
    assert!(legacy.1.get("choice").is_none());
    assert_eq!(legacy.1["eligible_count"], 2);
    let run = open(&f, &created.1).await;
    let qs = questions(&f, &run).await;
    let correct:String=sqlx::query_scalar("SELECT answer_snapshot->'choice'->>'correct_option_id' FROM learning_questions WHERE run_id=$1")
        .bind(Uuid::parse_str(run["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    let answer = strict_call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(&qs["items"][0], &correct),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    let path = format!(
        "/api/v1/me/learning-plans/{}/cycles",
        created.1["task"]["id"].as_str().unwrap()
    );
    let mut cycle = json!({"operation":"next","after_cycle_id":created.1["current_cycle"]["id"],"expected_revision":1});
    assert_eq!(
        call(&f, "POST", &format!("{path}/preview"), cycle.clone())
            .await
            .0,
        409
    );
    let next = strict_call(&f, "POST", &format!("{path}/preview"), cycle.clone()).await;
    assert_eq!(next.0, 200, "{}", next.1);
    assert_eq!(next.1["preview"]["choice"]["unavailable_count"], 1);
    cycle["preview_fingerprint"] = next.1["preview"]["preview_fingerprint"].clone();
    cycle["idempotency_key"] = json!(Uuid::now_v7());
    assert_eq!(strict_call(&f, "POST", &path, cycle.clone()).await.0, 400);
    cycle["accept_partial_choice"] = json!(true);
    let next = strict_call(&f, "POST", &path, cycle).await;
    assert_eq!(next.0, 200, "{}", next.1);
    assert_eq!(next.1["total_count"], 1);
    let mut tx = pool.begin().await.unwrap();
    assert!(
        sqlx::raw_sql(include_str!(
            "../migrations/20261031110000_strict_tiered_choice.down.sql"
        ))
        .execute(&mut *tx)
        .await
        .is_err()
    );
    tx.rollback().await.unwrap();
}

#[sqlx::test]
async fn strict_choice_semantics_migration_roundtrip_retains_original_records(pool: PgPool) {
    let _f = fixture(&pool).await;
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM dictionary.entry_contents")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261031110000_strict_tiered_choice.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261031110000_strict_tiered_choice.up.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM dictionary.entry_contents")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}

/// Manual natural-corpus evaluation. Input is a task-owned copy of published content;
/// never point this test at a shared database. Raw samples are not committed.
#[sqlx::test]
#[ignore]
async fn strict_choice_natural_corpus_audit(pool: PgPool) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::ERROR)
        .try_init();
    let sample: Value = serde_json::from_slice(
        &std::fs::read(std::env::var("CHOICE_NATURAL_SAMPLE").expect("owned sample path")).unwrap(),
    )
    .unwrap();
    let (state, auth, _) = learning_tasks_support::setup(&pool).await;
    sqlx::query("UPDATE student_profiles SET english_variant='AmE' WHERE user_id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let mut entries = Vec::new();
    let mut remap = std::collections::HashMap::new();
    for row in sample["entries"].as_array().unwrap() {
        let id = wordlists_support::full_entry(&pool, row["word"].as_str().unwrap()).await;
        remap.insert(
            row["snapshot"]["id"].as_str().unwrap().to_owned(),
            id.to_string(),
        );
        entries.push(id);
    }
    fn rebind(value: &mut Value, ids: &std::collections::HashMap<String, String>) {
        match value {
            Value::String(s) => {
                if let Some(new) = ids.get(s) {
                    *s = new.clone();
                }
            }
            Value::Array(xs) => {
                for x in xs {
                    rebind(x, ids);
                }
            }
            Value::Object(xs) => {
                for x in xs.values_mut() {
                    rebind(x, ids);
                }
            }
            _ => {}
        }
    }
    for (row, id) in sample["entries"].as_array().unwrap().iter().zip(&entries) {
        let mut snapshot = row["snapshot"].clone();
        rebind(&mut snapshot, &remap);
        sqlx::query("UPDATE lexicon.entry_publications SET snapshot=$2 WHERE id=(SELECT current_publication_id FROM lexicon.entries WHERE id=$1)")
            .bind(id).bind(snapshot).execute(&pool).await.unwrap();
    }
    let dataset:i64=sqlx::query_scalar("INSERT INTO dictionary.datasets(version,source_name,source_version,rules_version,terms_sha256,regions_sha256,status) VALUES('natural-choice-owned','Kaikki','owned-sample','owned','hash','hash','active') RETURNING id").fetch_one(&pool).await.unwrap();
    for row in sample["dictionary"].as_array().unwrap() {
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) VALUES($1,$2,$3,$4,$5,'owned-natural-sample')")
            .bind(dataset).bind(row["source_key"].as_str().unwrap()).bind(row["normalized_term"].as_str().unwrap()).bind(row["pos"].as_str().unwrap()).bind(&row["senses"]).execute(&pool).await.unwrap();
    }
    let f = Fixture {
        state,
        auth,
        list: Uuid::nil(),
        entries: entries.clone(),
    };
    let list = call(
        &f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&entries),
    )
    .await;
    assert_eq!(list.0, 200, "{}", list.1);
    let f = Fixture {
        list: Uuid::parse_str(list.1["id"].as_str().unwrap()).unwrap(),
        ..f
    };
    let mut input = preview(&f);
    input["task_type"] = json!("longterm");
    input["daily_question_count"] = Value::Null;
    let start = std::time::Instant::now();
    if let Err(e) = tsz_rust::learning_tasks::plans::preview(
        &pool,
        &f.auth,
        serde_json::from_value(input.clone()).unwrap(),
    )
    .await
    {
        use std::error::Error;
        panic!("natural preview cause: {:?}", e.source());
    }
    let legacy = call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(legacy.0, 200, "{}", legacy.1);
    let mut old = input.clone();
    old["idempotency_key"] = json!(Uuid::now_v7());
    old["name"] = json!("audit legacy");
    old["preview_fingerprint"] = legacy.1["preview_fingerprint"].clone();
    let p = call(&f, "POST", "/api/v1/me/learning-plans", old).await;
    assert_eq!(p.0, 200, "{}", p.1);
    let old_choices:i64=sqlx::query_scalar("SELECT count(*) FROM learning_cycle_units u JOIN learning_cycles c ON c.id=u.cycle_id WHERE c.task_id=$1 AND u.answer_snapshot->'choice' IS NOT NULL")
        .bind(Uuid::parse_str(p.1["task"]["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    input["choice_policy"] = json!("strict_tiered_v1");
    let result = strict_call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(result.0, 200, "{}", result.1);
    println!(
        "NATURAL_AUDIT {}",
        json!({"semantic_only_after_projection_fix":old_choices,"strict_preview":result.1,"elapsed_ms":start.elapsed().as_millis()})
    );
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("audit strict");
    input["accept_partial_choice"] = json!(true);
    input["preview_fingerprint"] = result.1["preview_fingerprint"].clone();
    let p = strict_call(&f, "POST", "/api/v1/me/learning-plans", input).await;
    assert_eq!(p.0, 200, "{}", p.1);
    let run = open(&f, &p.1).await;
    let run_id = Uuid::parse_str(run["id"].as_str().unwrap()).unwrap();
    let help:Option<Value>=sqlx::query_scalar("SELECT answer_snapshot FROM learning_questions WHERE run_id=$1 AND answer_snapshot->'keys' @> '[\"help\"]'")
        .bind(run_id).fetch_optional(&pool).await.unwrap();
    // Daily runs are bounded; verify the complete persisted target set for help.
    let help_unit:Value=sqlx::query_scalar("SELECT answer_snapshot FROM learning_cycle_units u JOIN learning_cycles c ON c.id=u.cycle_id WHERE c.task_id=$1 AND u.answer_snapshot->'keys' @> '[\"help\"]' LIMIT 1")
        .bind(Uuid::parse_str(p.1["task"]["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.expect("help must be eligible");
    assert!(help_unit["choice"].is_object());
    if let Some(help) = help {
        assert_eq!(help["choice"]["options"].as_array().unwrap().len(), 4);
        println!("HELP_AUDIT {}", help["choice"]["content"]);
    }
    let qs = questions(&f, &run).await;
    assert!(
        qs["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["options"].as_array().is_some_and(|o| o.len() == 4))
    );
    if let Ok(port) = std::env::var("CHOICE_ACCEPTANCE_PORT") {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let help_index = sample["entries"]
            .as_array()
            .unwrap()
            .iter()
            .position(|r| r["word"] == "help")
            .unwrap();
        let list=call(&f,"POST","/api/v1/me/wordlists",json!({
            "idempotency_key":Uuid::now_v7(),"name":"单选验收：帮助与自定义词",
            "items":[{"entry_id":entries[help_index],"private_note":""},{"item_id":Uuid::now_v7(),"custom_word":{"word":"starlight","definition":"星光"},"private_note":""}]
        })).await;
        assert_eq!(list.0, 200, "{}", list.1);
        let password = format!("Owned-choice-{}", Uuid::now_v7());
        let hash = tsz_rust::platform::Password::parse(&password)
            .unwrap()
            .hash()
            .await
            .unwrap();
        sqlx::query("UPDATE users SET password_hash=$2,display_name='单选隔离验收' WHERE id=$1")
            .bind(f.auth.subject)
            .bind(hash)
            .execute(&pool)
            .await
            .unwrap();
        let phone: String = sqlx::query_scalar("SELECT phone FROM users WHERE id=$1")
            .bind(f.auth.subject)
            .fetch_one(&pool)
            .await
            .unwrap();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(std::env::var("CHOICE_ACCEPTANCE_FILE").expect("owned fixture file"))
            .unwrap();
        write!(file,"{}",json!({"phone":phone,"password":password,"wordlist_id":list.1["id"],"api_port":port,"user_id":f.auth.subject})).unwrap();
        let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}"))
            .await
            .unwrap();
        println!("ACCEPTANCE_READY isolated router listening on {port}");
        axum::serve(listener, tsz_rust::router(f.state))
            .await
            .unwrap();
    }
}
#[sqlx::test]
async fn legacy_platform_learning_facts_survive_migration_roundtrip(pool: PgPool) {
    let f = fixture(&pool).await;
    let task = learning_tasks_support::create(&f.state, &f.auth, f.list, "longterm").await;
    let run = learning_tasks_support::start(&f.state, &f.auth, &task).await;
    let before = questions(&f, &run).await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261030070000_wordlist_practice.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261030070000_wordlist_practice.up.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(questions(&f, &run).await, before);
    let q = &before["items"][0];
    let answered = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(q, "apple"),
    )
    .await;
    assert_eq!(answered.0, 200, "{}", answered.1);
    assert_eq!(answered.1["is_correct"], true);
}
#[sqlx::test]
async fn platform_only_new_learning_facts_block_incompatible_rollback(pool: PgPool) {
    let f = fixture(&pool).await;
    let p = plan(&f).await;
    let down = include_str!("../migrations/20261030070000_wordlist_practice.down.sql");
    let mut tx = pool.begin().await.unwrap();
    let result = sqlx::raw_sql(down).execute(&mut *tx).await;
    tx.rollback().await.unwrap();
    assert!(
        result.is_err(),
        "new platform-only cycle must block rollback before a run exists"
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("new learning generation facts exist")
    );

    let run = open(&f, &p).await;
    let custom_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM learning_questions WHERE custom_item_id IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(custom_count, 0);
    // Isolate the run guard from the cycle guard, then restore both with the transaction.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE learning_cycles SET generation_version='choice_algorithm_v1',grading_version='choice_id_v1'")
        .execute(&mut *tx).await.unwrap();
    let result = sqlx::raw_sql(down).execute(&mut *tx).await;
    tx.rollback().await.unwrap();
    assert!(
        result.is_err(),
        "new platform-only run must independently block rollback"
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("new learning generation facts exist")
    );
    let page = questions(&f, &run).await;
    let q = &page["items"][0];
    let option = q["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["spelling"] == "apple")
        .unwrap()["option_id"]
        .as_str()
        .unwrap();
    let answered = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(q, option),
    )
    .await;
    assert_eq!(answered.0, 200, "{}", answered.1);
    assert_eq!(answered.1["is_correct"], true);
}
#[sqlx::test]
async fn old_choice_client_gets_an_explicit_update_requirement_for_spelling_fallback(pool: PgPool) {
    let f = fixture(&pool).await;
    let rejected = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview(&f),
        "choice-v1",
    )
    .await;
    assert_eq!(rejected.0, 409);
    assert!(rejected.1.to_string().contains("更新"));
    let plan = plan(&f).await;
    let run = open(&f, &plan).await;
    let path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    assert_eq!(
        call_with_capabilities(&f, "GET", &path, Value::Null, "choice-v1")
            .await
            .0,
        409
    );
    assert_eq!(call(&f, "GET", &path, Value::Null).await.0, 200);
}
#[sqlx::test]
async fn empty_bank_generates_only_when_run_opens_and_restores_grading_snapshots(pool: PgPool) {
    let f = fixture(&pool).await;
    let r = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(r.0, 200);
    assert_eq!(r.1["can_create"], true);
    let p = plan(&f).await;
    let deferred: Value =
        sqlx::query_scalar("SELECT answer_snapshot FROM learning_cycle_units LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(deferred["choice"]["deferred"], true);
    assert_eq!(deferred["choice"]["content"]["options"], json!([]));
    let run = open(&f, &p).await;
    let qs = questions(&f, &run).await;
    let q = &qs["items"][0];
    assert_eq!(q["options"].as_array().unwrap().len(), 4);
    assert!(q.get("correct_option_id").is_none());
    assert_eq!(q["feedback"], Value::Null);
    let stored: Value =
        sqlx::query_scalar("SELECT answer_snapshot FROM learning_questions LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored["choice"]["deferred"], false);
    assert_eq!(
        stored["choice"]["content"]["options"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let restored = questions(&f, &open(&f, &p).await).await;
    assert_eq!(restored, qs);
    let option = q["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["spelling"] == "apple")
        .unwrap()["option_id"]
        .as_str()
        .unwrap();
    assert!(Uuid::parse_str(option).is_ok());
    let path = format!(
        "/api/v1/me/learning-runs/{}/answers",
        run["id"].as_str().unwrap()
    );
    let body = learning_tasks_support::answer_body(q, option);
    let answer = call(&f, "POST", &path, body.clone()).await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    assert_eq!(answer.1["is_correct"], true);
    assert_eq!(
        call(&f, "POST", &path, body).await.1["answer_id"],
        answer.1["answer_id"]
    );
    let finished = questions(&f, &run).await;
    assert_eq!(
        finished["items"][0]["feedback"]["correct_option_id"],
        option
    );
    let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM question_bank),(SELECT count(*) FROM question_generations),(SELECT count(*) FROM learning_answers),(SELECT count(*) FROM learning_completions)").fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (0, 0, 1, 1));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_memory_events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}
#[sqlx::test]
async fn insufficient_distractors_fall_back_to_spelling_without_bank_fallback(pool: PgPool) {
    let f = fixture(&pool).await;
    for entry in &f.entries[2..] {
        wordlists_support::next::set_archived(&pool, *entry, true).await;
    }
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.0, 200);
    assert_eq!(p.1["can_create"], true);
    let p = plan(&f).await;
    let run = open(&f, &p).await;
    let qs = questions(&f, &run).await;
    assert!(qs["items"][0].get("options").is_none());
    let answer = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(&qs["items"][0], "apple"),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    assert_eq!(answer.1["is_correct"], true);
}
#[sqlx::test]
async fn choice_plan_keeps_platform_options_and_custom_spelling_with_persistent_progress(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    sqlx::query(
        "INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,1)",
    )
    .bind(f.list)
    .bind(Uuid::now_v7())
    .bind(json!({"word":"starlight","definition":"星光"}))
    .execute(&pool)
    .await
    .unwrap();
    let mut body = preview(&f);
    body["task_type"] = json!("longterm");
    body["daily_question_count"] = Value::Null;
    let preview = call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        body.clone(),
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 2);
    body["name"] = json!("混合练习");
    body["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    let plan = call(&f, "POST", "/api/v1/me/learning-plans", body).await;
    assert_eq!(plan.0, 200, "{}", plan.1);
    let run = open(&f, &plan.1).await;
    let qs = questions(&f, &run).await;
    for q in qs["items"].as_array().unwrap() {
        let answer = if let Some(options) = q["options"].as_array() {
            assert_eq!(options.len(), 4);
            options.iter().find(|o| o["spelling"] == "apple").unwrap()["option_id"]
                .as_str()
                .unwrap()
        } else {
            if q["prompt"]["definition"] == "星光" {
                "starlight"
            } else {
                "apple"
            }
        };
        let result = call(
            &f,
            "POST",
            &learning_tasks_support::answer_path(&run),
            learning_tasks_support::answer_body(q, answer),
        )
        .await;
        assert_eq!(result.0, 200, "{}", result.1);
        assert_eq!(result.1["is_correct"], true);
    }
    let refreshed = call(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            plan.1["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(refreshed.1["current_cycle"]["covered_count"], 2);
    assert_eq!(refreshed.1["current_run"]["state"], "completed");
    let invalid:i64=sqlx::query_scalar("SELECT count(*) FROM learning_questions WHERE custom_item_id IS NOT NULL AND (entry_id IS NOT NULL OR pos_id IS NOT NULL)").fetch_one(&pool).await.unwrap();
    assert_eq!(invalid, 0);
}
#[sqlx::test]
async fn partial_definition_overlap_is_not_a_valid_fourth_option(pool: PgPool) {
    let f = fixture(&pool).await;
    wordlists_support::next::republish(&pool, f.entries[1], |d| {
        d["senses"][0]["definitions"][0]["text"] = json!("苹果的果实")
    })
    .await;
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.0, 200);
    assert_eq!(p.1["can_create"], true);
    let p = plan(&f).await;
    let run = open(&f, &p).await;
    assert!(
        questions(&f, &run).await["items"][0]
            .get("options")
            .is_none()
    );
}
#[sqlx::test]
async fn source_withdrawal_hides_unanswered_choice_and_blocks_answers(pool: PgPool) {
    let f = fixture(&pool).await;
    let p = plan(&f).await;
    let run = open(&f, &p).await;
    let qs = questions(&f, &run).await;
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let changed = questions(&f, &run).await;
    assert_eq!(changed["items"][0]["content_available"], false);
    assert_eq!(changed["items"][0]["prompt"], Value::Null);
    let result = call(
        &f,
        "POST",
        &format!(
            "/api/v1/me/learning-runs/{}/answers",
            run["id"].as_str().unwrap()
        ),
        learning_tasks_support::answer_body(
            &qs["items"][0],
            qs["items"][0]["options"][0]["option_id"].as_str().unwrap(),
        ),
    )
    .await;
    assert_eq!(result.0, 409);
    let (_, m) = call(&f, "GET", "/api/v1/me/check-ins", Value::Null).await;
    assert_eq!(m["days"][0]["status"], "rest", "{m}");
}
async fn longterm_spelling_plan(f: &Fixture) -> Value {
    let mut input = preview(f);
    input["task_type"] = json!("longterm");
    input["daily_question_count"] = Value::Null;
    input["question_type"] = json!("spelling_zh_to_en");
    let (status, eligibility) = call(
        f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(status, 200, "{eligibility}");
    input["name"] = json!("切换前的拼写计划");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = eligibility["preview_fingerprint"].clone();
    let (status, created) = call(f, "POST", "/api/v1/me/learning-plans", input).await;
    assert_eq!(status, 200, "{created}");
    created
}

#[sqlx::test]
async fn longterm_spelling_rejects_archived_next_source_before_open(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let entries = [f.entries[0], f.entries[1]];
    fixture_list(&mut f, &entries).await;
    let plan = longterm_spelling_plan(&f).await;
    assert_eq!(plan["current_cycle"]["total_count"], 2);
    wordlists_support::next::set_archived(&pool, entries[0], true).await;
    let task = plan["task"]["id"].as_str().unwrap();
    let (status, result) = call(
        &f,
        "POST",
        &format!("/api/v1/me/learning-plans/{task}/runs"),
        learning_tasks_support::start_body(None),
    )
    .await;
    assert_eq!(status, 409, "{result}");
    let rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM learning_runs),(SELECT count(*) FROM learning_questions)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, (0, 0), "failed materialization must be atomic");
}

#[sqlx::test]
async fn historical_spelling_cycle_cannot_materialize_retired_units(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let entries = [f.entries[0], f.entries[1]];
    fixture_list(&mut f, &entries).await;
    let created = longterm_spelling_plan(&f).await;
    let task = created["task"]["id"].as_str().unwrap();
    let legacy =
        wordlists_support::historical_run_entry(&pool, f.list, f.entries[0], "apple").await;
    let carried: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_cycle_units WHERE entry_id=$1")
            .bind(legacy)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(carried, 1);
    let (status, result) = call(
        &f,
        "POST",
        &format!("/api/v1/me/learning-plans/{task}/runs"),
        learning_tasks_support::start_body(None),
    )
    .await;
    assert_eq!(
        status, 200,
        "the remaining reviewed entry can still be practiced: {result}"
    );
    let new_questions: Vec<Uuid> =
        sqlx::query_scalar("SELECT entry_id FROM learning_questions WHERE run_id=$1")
            .bind(serde_json::from_value::<Uuid>(result["id"].clone()).unwrap())
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        new_questions,
        vec![entries[1]],
        "retired units must never be copied into a new run"
    );
}

async fn historical_distractor(pool: &PgPool, question_id: Uuid) -> (Uuid, Uuid) {
    use sha2::{Digest, Sha256};
    use tsz_rust::question_bank::dto::QuestionCandidate;
    // Reconstruct the stored form of a pre-cutover option from its frozen content.
    // V3 fingerprints bind the candidate to the publication, without the Next review generation.
    let mut snapshot: Value =
        sqlx::query_scalar("SELECT answer_snapshot FROM learning_questions WHERE id=$1")
            .bind(question_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let content = &mut snapshot["choice"]["content"];
    let target = content["target"]["source"]["entry_id"].clone();
    let stored = content["options"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|opt| opt["candidate"]["source"]["entry_id"] != target)
        .unwrap();
    let mut candidate: QuestionCandidate =
        serde_json::from_value(stored["candidate"].clone()).unwrap();
    let replaced = candidate.source.entry_id;
    let legacy = wordlists_support::entry(pool, &candidate.spelling).await;
    let legacy_publication: Uuid = sqlx::query_scalar(
        "UPDATE lexicon.entry_publications legacy SET snapshot=legacy.snapshot || jsonb_build_object('forms',p.snapshot->'forms','meanings',p.snapshot->'meanings') FROM learning_source.current_publications p WHERE legacy.entry_id=$1 AND p.entry_id=$2 RETURNING legacy.id")
        .bind(legacy).bind(replaced).fetch_one(pool).await.unwrap();
    candidate.source.entry_id = legacy;
    candidate.source.publication_id = legacy_publication;
    let fingerprint = |bytes: Vec<u8>| {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    candidate.candidate_ref = fingerprint(serde_json::to_vec(&candidate.source).unwrap());
    candidate.other_definitions.clear(); // This V3 word has one Chinese definition and no equivalents.
    candidate.content_fingerprint.clear();
    candidate.content_fingerprint = fingerprint(serde_json::to_vec(&candidate).unwrap());
    stored["candidate"] = serde_json::to_value(candidate).unwrap();
    sqlx::query("UPDATE learning_questions SET answer_snapshot=$1 WHERE id=$2")
        .bind(snapshot)
        .bind(question_id)
        .execute(pool)
        .await
        .unwrap();

    (replaced, legacy)
}

#[sqlx::test]
async fn answered_choice_with_historical_distractor_obeys_current_visibility(pool: PgPool) {
    let f = fixture(&pool).await;
    let run = open(&f, &plan(&f).await).await;
    let page = questions(&f, &run).await;
    let question = &page["items"][0];
    let question_id: Uuid = serde_json::from_value(question["id"].clone()).unwrap();
    let option = question["options"][0]["option_id"].as_str().unwrap();
    let (status, answer) = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(question, option),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    let before = questions(&f, &run).await;

    let (replaced, legacy) = historical_distractor(&pool, question_id).await;
    wordlists_support::next::set_archived(&pool, replaced, true).await;
    let historical = questions(&f, &run).await;
    assert_eq!(
        historical["items"][0]["content_available"], true,
        "{historical}"
    );
    assert_eq!(
        historical["items"][0]["prompt"],
        before["items"][0]["prompt"]
    );
    assert_eq!(
        historical["items"][0]["feedback"],
        before["items"][0]["feedback"]
    );
    assert!(historical["items"][0]["feedback"].is_object());
    // Only three eligible Next words remain. A new run cannot fill the fourth slot from V3.
    assert_spelling_fallback(&f).await;
    sqlx::query("UPDATE lexicon.entries SET teaching_eligible=false WHERE id=$1")
        .bind(legacy)
        .execute(&pool)
        .await
        .unwrap();
    let hidden = questions(&f, &run).await;
    let row = &hidden["items"][0];
    assert_eq!(row["answered"], true);
    assert_eq!(row["content_available"], false);
    assert!(row["prompt"].is_null() && row["feedback"].is_null());
}

#[sqlx::test]
async fn legacy_full_choice_snapshots_do_not_require_bank_records(pool: PgPool) {
    let f = fixture(&pool).await;
    let p = plan(&f).await;
    let run = open(&f, &p).await;
    sqlx::query(
        "UPDATE learning_questions SET answer_snapshot=answer_snapshot #- '{choice,deferred}'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let restored = questions(&f, &run).await;
    assert_eq!(restored["items"][0]["content_available"], true);
    assert_eq!(restored["items"][0]["options"].as_array().unwrap().len(), 4);
}
#[sqlx::test]
async fn retired_workbench_and_generation_routes_are_not_mounted(pool: PgPool) {
    let f = fixture(&pool).await;
    for (method, path) in [
        ("GET", "/api/v1/admin/question-bank/questions"),
        ("POST", "/api/v1/admin/question-bank/generations"),
        ("POST", "/api/v1/admin/question-bank/batches"),
        (
            "GET",
            "/api/internal/agent/v1/requests/00000000-0000-0000-0000-000000000001/context",
        ),
    ] {
        assert_eq!(call(&f, method, path, json!({})).await.0, 404, "{path}");
    }
}

#[sqlx::test]
async fn published_incoming_synonym_links_are_excluded_even_with_different_glosses(pool: PgPool) {
    let f = fixture(&pool).await;
    let target: Uuid = sqlx::query_scalar(
        "SELECT id FROM lexicon_next.nodes WHERE entry_id=$1 AND kind='sense' LIMIT 1",
    )
    .bind(f.entries[0])
    .fetch_one(&pool)
    .await
    .unwrap();
    wordlists_support::next::republish(&pool,f.entries[1],|d| d["senses"][0]["relations"]=json!([{"id":Uuid::now_v7(),"relation":"synonym","target_word_id":f.entries[0],"target_sense_id":target,"score":"1"}])).await;
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["can_create"], true);
    let p = plan(&f).await;
    let run = open(&f, &p).await;
    assert!(
        questions(&f, &run).await["items"][0]
            .get("options")
            .is_none()
    );
}
#[sqlx::test]
async fn losing_distractors_before_open_falls_back_to_spelling(pool: PgPool) {
    let f = fixture(&pool).await;
    let p = plan(&f).await;
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let run = open(&f, &p).await;
    let q = questions(&f, &run).await;
    assert_eq!(q["items"][0]["content_available"], true);
    assert!(q["items"][0].get("options").is_none());
    assert_eq!(open(&f, &p).await["id"], run["id"]);
    let answer = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(&q["items"][0], "apple"),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    assert_eq!(answer.1["is_correct"], true);
}
#[sqlx::test]
async fn retirement_preserves_old_facts_and_refuses_rollback_after_on_demand_cycles(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../migrations/20261030030000_retire_question_bank.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let f = fixture(&pool).await;
    let admin = wordlists_support::admin(&pool).await;
    let g = Uuid::now_v7();
    let q = Uuid::now_v7();
    sqlx::query("INSERT INTO question_generations(id,created_by,security_version,permission_version,request_key,request_hash,target,question_level,answer_profile) VALUES($1,$2,0,0,$1,'hash','{}','A1','BrE')").bind(g).bind(admin).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO question_bank(id,generation_id,state,content,original_content,target_entry_id,target_sense_id,target_publication_id,question_level,answer_profile,created_by,review_id,question_revision_id) VALUES($1,$2,'approved','{\"sentinel\":true}','{\"sentinel\":true}',$3,$1,$1,'A1','BrE',$4,$1,$1)").bind(q).bind(g).bind(f.entries[0]).bind(admin).execute(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261030030000_retire_question_bank.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let row: (String, Value) =
        sqlx::query_as("SELECT state,content FROM question_bank WHERE id=$1")
            .bind(q)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row, ("disabled".into(), json!({"sentinel":true})));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM question_generations WHERE id=$1")
            .bind(g)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "cancelled"
    );
    sqlx::raw_sql(include_str!(
        "../migrations/20261030030000_retire_question_bank.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    plan(&f).await;
    assert!(
        sqlx::raw_sql(include_str!(
            "../migrations/20261030030000_retire_question_bank.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM question_bank WHERE id=$1 AND state='disabled'"
        )
        .bind(q)
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
}

#[sqlx::test]
async fn longterm_source_loss_cannot_copy_deferred_empty_questions_into_a_run(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let grape = wordlists_support::next::entry(&pool, "grape").await;
    wordlists_support::next::republish(&pool, grape, |d| {
        d["senses"][0]["definitions"][0]["text"] = json!("葡萄")
    })
    .await;
    let list = account_deletion_support::call(
        &f.state,
        &f.auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&f.entries[..2]),
    )
    .await;
    assert_eq!(list.0, 200);
    f.list = Uuid::parse_str(list.1["id"].as_str().unwrap()).unwrap();
    let mut input = preview(&f);
    input["task_type"] = json!("longterm");
    input["daily_question_count"] = Value::Null;
    let previewed = call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(previewed.1["eligible_count"], 2);
    input["preview_fingerprint"] = previewed.1["preview_fingerprint"].clone();
    input["name"] = json!("长任务按需");
    input["idempotency_key"] = json!(Uuid::now_v7());
    let p = call(&f, "POST", "/api/v1/me/learning-plans", input).await;
    assert_eq!(p.0, 200, "{}", p.1);
    wordlists_support::next::set_archived(&pool, f.entries[0], true).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        p.1["task"]["id"].as_str().unwrap()
    );
    let r = call(&f, "POST", &path, learning_tasks_support::start_body(None)).await;
    assert_eq!(r.0, 409, "{}", r.1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_runs")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    wordlists_support::next::set_archived(&pool, f.entries[0], false).await;
    // Restoration has a new generation; a fresh plan can use the restored source.
    assert_eq!(
        call(&f, "POST", &path, learning_tasks_support::start_body(None))
            .await
            .0,
        409
    );
    let mut fresh_input = preview(&f);
    fresh_input["task_type"] = json!("longterm");
    fresh_input["daily_question_count"] = Value::Null;
    let fresh_preview = call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        fresh_input.clone(),
    )
    .await;
    fresh_input["preview_fingerprint"] = fresh_preview.1["preview_fingerprint"].clone();
    fresh_input["name"] = json!("重新审核后");
    fresh_input["idempotency_key"] = json!(Uuid::now_v7());
    let (code, fresh) = call(&f, "POST", "/api/v1/me/learning-plans", fresh_input).await;
    assert_eq!(code, 200, "{fresh}");
    let run = open(&f, &fresh).await;
    let qs = questions(&f, &run).await;
    assert_eq!(qs["items"].as_array().unwrap().len(), 2);
    assert!(qs["items"].as_array().unwrap().iter().all(|q| {
        q.get("options")
            .is_none_or(|o| o.as_array().is_some_and(|options| options.len() == 4))
    }));
}

// Real publication/index triggers stay enabled; these are owned synthetic corpus rows.
async fn seed_corpus(
    pool: &PgPool,
    template: Uuid,
    count: usize,
    entry_base: u128,
    publication_base: u128,
    prefix: &str,
    definition: &str,
) -> Vec<Uuid> {
    let (mut native,mut reviewed,admin):(Value,Value,Uuid)=sqlx::query_as("SELECT p.snapshot,r.snapshot,e.owner_id FROM lexicon_next.dictionary_publications p JOIN learning_source.reviewed_publications r ON r.id=p.publication_id JOIN lexicon_next.entries e ON e.id=p.entry_id WHERE e.id=$1").bind(template).fetch_one(pool).await.unwrap();
    for (doc, pointer) in [
        (&mut native, "/draft/form_editor"),
        (&mut reviewed, "/forms"),
    ] {
        let forms = doc.pointer_mut(pointer).unwrap();
        forms["pos"][0]["forms"].as_array_mut().unwrap().truncate(1);
        forms["pos"][0]["form_groups"][0]["members"]
            .as_array_mut()
            .unwrap()
            .truncate(1);
        if let Some(c) = forms.get_mut("contents").and_then(Value::as_array_mut) {
            c.truncate(1);
        }
    }
    native["draft"]["senses"][0]["definitions"][0]["text"] = json!(definition);
    // The cloned publication must not retain the template's unrelated translation.
    native["draft"]["senses"][0]["equivalents"][0]["text"] = json!(definition);
    reviewed["meanings"]["pos"][0]["senses"][0]["definitions"][0]["content"]["text"] =
        json!(definition);
    if reviewed.get("known_equivalents").is_some() {
        reviewed["known_equivalents"] = json!([definition]);
    }
    let ids: Vec<_> = (0..count)
        .map(|i| Uuid::from_u128(entry_base + i as u128))
        .collect();
    let pubs: Vec<_> = (0..count)
        .map(|i| Uuid::from_u128(publication_base + i as u128))
        .collect();
    for (offset, chunk) in ids.chunks(250).enumerate() {
        let begin = offset * 250;
        let mut rows = Vec::new();
        for (j, id) in chunk.iter().enumerate() {
            let mut c = reviewed.clone();
            let mut raw = native.clone();
            let number = begin + j;
            let word = if prefix == "target" {
                // Spread targets over 676 prefixes rather than measuring a single hot prefix.
                format!(
                    "{}{}unit{number:04}",
                    char::from(b'a' + ((number / 26) % 26) as u8),
                    char::from(b'a' + (number % 26) as u8)
                )
            } else {
                format!("{prefix}{number:04}")
            };
            c["id"] = json!(id);
            c["presentation"]["label"] = json!(word);
            for side in ["uk", "us"] {
                c["forms"]["pos"][0]["forms"][0]["regional_variants"][side]["spelling"] =
                    json!(word);
            }
            raw["draft"]["headword"] = json!(word);
            for side in ["uk", "us"] {
                raw["draft"]["form_editor"]["contents"][0]["regional_variants"][side]["spelling"] =
                    json!(word);
            }
            rows.push(json!({"id":id,"pub":pubs[begin+j],"word":word,"raw":raw,"doc":c}));
        }
        let mut tx = pool.begin().await.unwrap();
        for statement in [
            "INSERT INTO lexicon_next.entries(id,kind,target_language,medium_locale,headword,owner_id,revision,lifecycle_revision,status) SELECT id,'word','en','zh-Hans',word,$2,1,1,'published' FROM fixture",
            "INSERT INTO lexicon_next.draft_revisions(entry_id,revision,actor_id,document) SELECT id,1,$2,raw->'draft' FROM fixture",
            "INSERT INTO lexicon_next.publications(id,entry_id,revision,lifecycle_revision,published_by_admin_id,snapshot) SELECT pub,id,1,1,$2,raw FROM fixture",
            "INSERT INTO learning_source.identities(id,next_id) SELECT id,id FROM fixture",
            "INSERT INTO learning_source.reviewed_publications(id,entry_id,snapshot) SELECT pub,id,doc FROM fixture",
            "INSERT INTO learning_source.reviews(entry_id,publication_id,lifecycle_revision,approved,actor_id) SELECT id,pub,1,true,$2 FROM fixture",
            "INSERT INTO learning_source.next_surfaces(publication_id,surface) SELECT pub,word FROM fixture",
            "INSERT INTO learning_source.next_choice_candidates(publication_id,entry_id,pos_id,sense_id,definition_id,form_id,answer_profile,level,part_of_speech,spelling,definition,accepted_keys,definition_keys)
             SELECT f.pub,f.id,(f.doc#>>'{forms,pos,0,pos_id}')::uuid,(f.doc#>>'{meanings,pos,0,senses,0,id}')::uuid,(f.doc#>>'{meanings,pos,0,senses,0,definitions,0,id}')::uuid,(f.doc#>>'{forms,pos,0,forms,0,id}')::uuid,profile,'A1','noun',f.word,f.doc#>>'{meanings,pos,0,senses,0,definitions,0,content,text}',ARRAY[f.word],ARRAY[f.doc#>>'{meanings,pos,0,senses,0,definitions,0,content,text}'] FROM fixture f CROSS JOIN unnest(ARRAY['BrE','AmE']) profile"
        ]{
            let query=format!("WITH fixture AS (SELECT x.* FROM jsonb_to_recordset($1) x(id uuid,pub uuid,word text,raw jsonb,doc jsonb) WHERE $2::uuid IS NOT NULL) {statement}");
            sqlx::query(sqlx::AssertSqlSafe(query)).bind(sqlx::types::Json(&rows)).bind(admin).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        let dataset: i64 =
            sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status='active'")
                .fetch_one(pool)
                .await
                .unwrap();
        let mut insert = sqlx::QueryBuilder::new(
            "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) ",
        );
        insert.push_values(&rows,|mut b,row|{
            let word=row["word"].as_str().unwrap();
            let gloss=if definition=="目标" {"synthetic target meaning"} else {"synthetic alternative meaning"};
            b.push_bind(dataset).push_bind(word).push_bind(word).push("'noun'").push_bind(json!([{"glosses":[gloss],"hypernyms":[{"word":if prefix=="lookalike" {"fruit"}else{"fixture domain"}}],"synonyms":if prefix=="lookalike"{json!([{"word":"apple"}])}else{json!([])},"translations":[{"code":"zh","word":definition}]}])).push("'owned-scale-fixture'");
        });
        insert.build().execute(pool).await.unwrap();
    }
    ids
}
#[sqlx::test]
async fn paged_recall_continues_past_overlapping_entries(pool: PgPool) {
    let f = fixture(&pool).await;
    seed_corpus(&pool, f.entries[0], 80, 100, 10000, "lookalike", "相似物").await;
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert!(p.1["eligible_count"].as_i64().unwrap() >= 1);
    assert_eq!(p.1["can_create"], true);
    let plan = plan(&f).await;
    let run = open(&f, &plan).await;
    let page = questions(&f, &run).await;
    assert_eq!(page["items"][0]["prompt"]["definition"], "苹果");
    assert_eq!(page["items"][0]["options"].as_array().unwrap().len(), 4);
}
#[sqlx::test]
#[ignore = "manual 50k publication/1000-target performance evidence; run explicitly before shipping changes to recall"]
async fn on_demand_scale_50k_candidates_1000_targets(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let seed_started = std::time::Instant::now();
    seed_corpus(
        &pool,
        f.entries[0],
        50000,
        0x80000000000000000000000000000000,
        0x90000000000000000000000000000000,
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "备用",
    )
    .await;
    let ids = seed_corpus(
        &pool,
        f.entries[0],
        1000,
        0x20000000000000000000000000000000,
        0x30000000000000000000000000000000,
        "target",
        "目标",
    )
    .await;
    let list = account_deletion_support::call(
        &f.state,
        &f.auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&ids),
    )
    .await;
    assert_eq!(list.0, 200, "{}", list.1);
    f.list = Uuid::parse_str(list.1["id"].as_str().unwrap()).unwrap();
    eprintln!("scale corpus prepared in {:?}", seed_started.elapsed());
    let request_started = std::time::Instant::now();
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    let elapsed = request_started.elapsed();
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["eligible_count"], 1000);
    assert_eq!(p.1["can_create"], true);
    eprintln!(
        "50k published distractors, 1000 target units: preview {:?}",
        elapsed
    );
    // Keep candidate evidence intact but remove target relations to exercise the
    // supplemental path against the same large, indexed, task-owned corpus.
    sqlx::query("UPDATE dictionary.entry_contents SET senses=(SELECT jsonb_agg(s-'hypernyms') FROM jsonb_array_elements(senses)s) WHERE source_locator='owned-scale-fixture' AND senses @> '[{\"translations\":[{\"code\":\"zh\",\"word\":\"目标\"}]}]'")
        .execute(&pool).await.unwrap();
    let mut strict = preview(&f);
    strict["choice_policy"] = json!("strict_tiered_v1");
    let started = std::time::Instant::now();
    let p = strict_call(&f, "POST", "/api/v1/me/learning-plans/preview", strict).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["eligible_count"], 1000);
    assert_eq!(p.1["choice"]["unavailable_count"], 0);
    eprintln!(
        "50k supplemental candidates, 1000 targets: preview {:?}",
        started.elapsed()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM question_bank")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test]
async fn semantic_relation_beats_spelling_only_neighbour_and_missing_evidence_does_not_fill(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    wordlists_support::next::published_entry(&pool, "airport", &["机场"]).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,'airport','airport','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'").bind(json!([{"glosses":["aircraft landing facility"],"hypernyms":[{"word":"transport facility"}],"translations":[{"code":"zh","word":"机场"}]}])).execute(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM dictionary.choice_semantics WHERE normalized_term='airport'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
    let p = plan(&f).await;
    let run = open(&f, &p).await;
    let qs = questions(&f, &run).await;
    let names: Vec<_> = qs["items"][0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["spelling"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"airport"));
    assert_eq!(names.len(), 4);
    sqlx::query(
        "DELETE FROM dictionary.entry_contents WHERE normalized_term IN ('tomato','alternate3')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.0, 200);
    assert_eq!(p.1["can_create"], true);
    assert_spelling_fallback(&f).await;
}
#[sqlx::test]
async fn hidden_dictionary_equivalence_and_other_senses_block_second_answers(pool: PgPool) {
    let f = fixture(&pool).await;
    // Candidate's displayed sense is orange; another sense explicitly defines it as apple.
    sqlx::query("UPDATE dictionary.entry_contents SET senses=senses || $1::jsonb WHERE normalized_term='orange'").bind(json!([{"id":"hidden","glosses":["Synonym of apple."],"translations":[{"code":"zh","word":"另一词义"}]}])).execute(&pool).await.unwrap();
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["can_create"], true);
    assert_spelling_fallback(&f).await;
}
#[sqlx::test]
async fn inactive_dictionary_and_projection_overflow_fail_closed(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("UPDATE dictionary.datasets SET status='retired' WHERE status='active'")
        .execute(&pool)
        .await
        .unwrap();
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.1["can_create"], true);
    assert_spelling_fallback(&f).await;
    sqlx::query("UPDATE dictionary.datasets SET status='active' WHERE version='choice-fixture'")
        .execute(&pool)
        .await
        .unwrap();
    let excessive: Vec<_> = (0..257)
        .map(|_| json!({"glosses":["unresolved secondary sense"]}))
        .collect();
    sqlx::query("UPDATE dictionary.entry_contents SET senses=$1 WHERE normalized_term='tomato'")
        .bind(json!(excessive))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM dictionary.choice_semantics WHERE normalized_term='tomato'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.1["can_create"], true);
    assert_spelling_fallback(&f).await;
}
#[sqlx::test]
async fn semantic_projection_roundtrip_and_dictionary_updates_are_consistent(pool: PgPool) {
    let f = fixture(&pool).await;
    assert!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM dictionary.choice_semantics")
            .fetch_one(&pool)
            .await
            .unwrap()
            > 0
    );
    sqlx::raw_sql(concat!(
        include_str!("../migrations/20261220143000_initial_choice_batches.down.sql"),
        "\n",
        include_str!("../migrations/20261216110000_choice_preview_catalogue_version.down.sql"),
        "\n",
        include_str!("../migrations/20261030040000_choice_semantics.down.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(concat!(
        include_str!("../migrations/20261030040000_choice_semantics.up.sql"),
        "\n",
        include_str!("../migrations/20261216110000_choice_preview_catalogue_version.up.sql"),
        "\n",
        include_str!("../migrations/20261220143000_initial_choice_batches.up.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.1["can_create"], true);
    sqlx::query("UPDATE dictionary.entry_contents SET senses='[]' WHERE normalized_term='tomato'")
        .execute(&pool)
        .await
        .unwrap();
    let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
    assert_eq!(p.1["can_create"], true);
    assert_spelling_fallback(&f).await;
}

#[sqlx::test]
async fn malformed_equivalence_evidence_is_not_silently_treated_as_no_synonyms(pool: PgPool) {
    let f = fixture(&pool).await;
    let original: Value = sqlx::query_scalar(
        "SELECT senses FROM dictionary.entry_contents WHERE normalized_term='tomato'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    for (field, malformed) in [
        ("synonyms", json!([{"unknown":"apple"}])),
        ("synonyms", json!([""])),
        ("translations", json!([{"code":"zh","word":null}])),
        ("translations", json!([{"word":"苹果"}])),
    ] {
        let mut senses = original.clone();
        senses[0][field] = malformed;
        sqlx::query(
            "UPDATE dictionary.entry_contents SET senses=$1 WHERE normalized_term='tomato'",
        )
        .bind(senses)
        .execute(&pool)
        .await
        .unwrap();
        let p = call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
        assert_eq!(p.0, 200, "{field}: {}", p.1);
        assert_eq!(p.1["can_create"], true, "{field}");
        assert_spelling_fallback(&f).await;
    }
}
#[sqlx::test]
async fn dictionary_import_before_publication_is_indexed_when_word_becomes_active(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,'peach','peach','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'").bind(json!([{"glosses":["pink stone summer fruit"],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":"桃子"}]}])).execute(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM dictionary.choice_semantics WHERE normalized_term='peach'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    let _ = wordlists_support::full_entry(&pool, "peach").await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM dictionary.choice_semantics WHERE normalized_term='peach'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
    let _ = f;
}

#[sqlx::test]
async fn restored_and_upgraded_sources_refresh_dictionary_evidence(pool: PgPool) {
    let _fixture = fixture(&pool).await;
    let entry = wordlists_support::next::published_entry(&pool, "peach", &["桃子"]).await;
    let count = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM dictionary.choice_semantics WHERE normalized_term='peach'",
        )
        .fetch_one(&pool)
    };
    wordlists_support::next::set_archived(&pool, entry, true).await;
    sqlx::query(
        "INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
         SELECT id,'peach','peach','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'",
    )
        .bind(json!([{"glosses":["an edible summer fruit"],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":"桃子"}]}]))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        count().await.unwrap(),
        0,
        "archive is outside the learning source"
    );
    wordlists_support::next::set_archived(&pool, entry, false).await;
    assert_eq!(
        count().await.unwrap(),
        1,
        "restoring must refresh dictionary evidence"
    );

    // Model an old release with a retained projection and a withdrawn approval.
    sqlx::query(
        "INSERT INTO learning_source.reviews(entry_id,publication_id,lifecycle_revision,approved,actor_id)
         SELECT e.id, p.id, e.lifecycle_revision, history.approved, e.owner_id
         FROM lexicon_next.entries e
         JOIN lexicon_next.publications p ON p.entry_id=e.id
         CROSS JOIN (VALUES (true, 1), (false, 2)) AS history(approved, position)
         WHERE e.id=$1
         ORDER BY history.position",
    )
    .bind(entry)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261207103000_published_learning_sources.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE dictionary.entry_contents SET senses=$1 WHERE normalized_term='peach'")
        .bind(json!([{"glosses":["a round summer fruit"],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":"桃子"}]}]))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(count().await.unwrap(), 0);
    sqlx::raw_sql(include_str!(
        "../migrations/20261207103000_published_learning_sources.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        count().await.unwrap(),
        1,
        "existing publications regain evidence on upgrade"
    );
}

#[sqlx::test]
async fn adjective_pos_and_explicit_antonym_evidence_are_used_without_spelling_similarity(
    pool: PgPool,
) {
    let mut f = fixture(&pool).await;
    let dataset: i64 =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status='active'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let mut ids = Vec::new();
    for (word, zh, gloss) in [
        ("happy", "高兴的", "feeling pleasure and delight"),
        ("sad", "悲伤的", "feeling sorrow and unhappiness"),
        ("calm", "平静的", "without strong agitation"),
        ("angry", "愤怒的", "feeling strong displeasure"),
    ] {
        let id = wordlists_support::next::published_entry(&pool, word, &[zh]).await;
        let sub:String=sqlx::query_scalar("SELECT s.code FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id WHERE p.code='adjective' ORDER BY s.code LIMIT 1").fetch_one(&pool).await.unwrap();
        wordlists_support::next::republish(&pool, id, |d| {
            d["senses"][0]["part_of_speech"] = json!("adjective");
            d["senses"][0]["sub_pos"] = json!(sub);
            d["form_editor"]["pos"][0]["pos"] = json!("adjective")
        })
        .await;
        let senses = json!([{"glosses":[gloss],"hypernyms":[{"word":"emotion"}],"translations":[{"code":"zh","word":zh}],"antonyms":if word=="happy"{json!([{"word":"sad"}])}else{json!([])}}]);
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) VALUES($1,$2,$2,'adj',$3,'owned-fixture')").bind(dataset).bind(word).bind(senses).execute(&pool).await.unwrap();
        ids.push(id);
    }
    let list = account_deletion_support::call(
        &f.state,
        &f.auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&ids[..1]),
    )
    .await;
    assert_eq!(list.0, 200);
    f.list = Uuid::parse_str(list.1["id"].as_str().unwrap()).unwrap();
    let p = plan(&f).await;
    let run = open(&f, &p).await;
    let snapshot: Value = sqlx::query_scalar(
        "SELECT answer_snapshot FROM learning_questions ORDER BY position LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        snapshot["choice"]["content"]["options"][1]["candidate"]["spelling"],
        "sad"
    );
    let qs = questions(&f, &run).await;
    let mut words: Vec<_> = qs["items"][0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["spelling"].as_str().unwrap())
        .collect();
    words.sort();
    assert_eq!(words, vec!["angry", "calm", "happy", "sad"]);
}

async fn mastery_plan(f: &Fixture, kind: &str, choice: bool, count: i32) -> Value {
    let mut body = preview(f);
    body["practice_mode"] = json!("mastery_v1");
    body["question_type"] = json!(if choice {
        "choice_zh_to_en"
    } else {
        "spelling_zh_to_en"
    });
    body["task_type"] = json!(kind);
    body["daily_question_count"] = if kind == "daily" {
        json!(count)
    } else {
        Value::Null
    };
    let p = call(f, "POST", "/api/v1/me/learning-plans/preview", body.clone()).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["can_create"], true, "{}", p.1);
    body["name"] = json!("mastery-owned-fixture");
    body["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    let p = call(f, "POST", "/api/v1/me/learning-plans", body).await;
    assert_eq!(p.0, 200, "{}", p.1);
    p.1
}
async fn fixture_list(f: &mut Fixture, ids: &[Uuid]) {
    let list = account_deletion_support::call(
        &f.state,
        &f.auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(ids),
    )
    .await;
    assert_eq!(list.0, 200, "{}", list.1);
    f.list = Uuid::parse_str(list.1["id"].as_str().unwrap()).unwrap();
}
#[sqlx::test]
async fn mastery_bounds_new_words_total_attempts_and_spaced_retries(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = seed_corpus(&pool, f.entries[0], 40, 500, 20000, "mastery", "备用").await;
    fixture_list(&mut f, &ids).await;
    let p = mastery_plan(&f, "longterm", false, 20).await;
    let r = open(&f, &p).await;
    assert_eq!(r["target_count"], 20);
    assert_eq!(r["practice_mode"], "mastery_v1");
    let run = r["id"].as_str().unwrap();
    let mut prompts = Vec::new();
    for n in 0..30 {
        let page = call(
            &f,
            "GET",
            &format!("/api/v1/me/learning-runs/{run}/questions?page_size=50"),
            Value::Null,
        )
        .await;
        let next = page.1["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["answered"] == false)
            .unwrap();
        prompts.push(next["prompt"].clone());
        let answer =
            json!({"idempotency_key":Uuid::now_v7(),"question_id":next["id"],"answer":"不确定"});
        let receipt = call(
            &f,
            "POST",
            &format!("/api/v1/me/learning-runs/{run}/answers"),
            answer.clone(),
        )
        .await;
        assert_eq!(receipt.0, 200, "{n}: {}", receipt.1);
        assert_eq!(receipt.1["run"]["answered_count"], n + 1);
        assert!(receipt.1["run"]["target_count"].as_i64().unwrap() <= 30);
        let replay = call(
            &f,
            "POST",
            &format!("/api/v1/me/learning-runs/{run}/answers"),
            answer,
        )
        .await;
        assert_eq!(replay.1["answer_id"], receipt.1["answer_id"]);
    }
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE NOT is_repeat),count(*) FILTER(WHERE is_repeat) FROM learning_answers WHERE run_id=$1").bind(Uuid::parse_str(run).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (30, 20, 10));
    let gaps:Vec<i32>=sqlx::query_scalar("SELECT q.position-p.position FROM learning_questions q JOIN learning_questions p ON p.id=q.retry_of WHERE q.run_id=$1").bind(Uuid::parse_str(run).unwrap()).fetch_all(&pool).await.unwrap();
    assert!(gaps.iter().all(|gap| *gap >= 4));
    let fresh = open(&f, &p).await;
    assert_ne!(fresh["id"], r["id"]);
    assert_eq!(fresh["target_count"], 20);
    let overlap:i64=sqlx::query_scalar("SELECT count(*) FROM learning_questions q WHERE q.run_id=$1 AND EXISTS(SELECT 1 FROM learning_questions old WHERE old.run_id=$2 AND old.unit_key=q.unit_key)").bind(Uuid::parse_str(fresh["id"].as_str().unwrap()).unwrap()).bind(Uuid::parse_str(run).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(overlap, 0);
}
#[sqlx::test]
async fn mastery_choice_confirmation_is_cross_day_and_snapshots_restore(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    let p = mastery_plan(&f, "longterm", true, 20).await;
    let r = open(&f, &p).await;
    let run = r["id"].as_str().unwrap();
    for _ in 0..4 {
        let qs = questions(&f, &r).await;
        let q = qs["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["answered"] == false)
            .unwrap();
        let correct:String=sqlx::query_scalar("SELECT answer_snapshot->'choice'->>'correct_option_id' FROM learning_questions WHERE id=$1").bind(Uuid::parse_str(q["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
        let a = call(
            &f,
            "POST",
            &format!("/api/v1/me/learning-runs/{run}/answers"),
            json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"answer":correct}),
        )
        .await;
        assert_eq!(a.0, 200, "{}", a.1);
    }
    let state = call(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            p["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(state.1["mastery"]["mastered_count"], 0);
    assert_eq!(state.1["mastery"]["learning_count"], 4);
    assert_eq!(state.1["current_cycle"]["covered_count"], 0);
    assert_eq!(state.1["current_cycle"]["remaining_count"], 4);
    let cycles = call(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}/cycles",
            p["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(cycles.1["items"][0]["covered_count"], 0);
    assert_eq!(state.1["status"], "review_waiting");
    // Move only owned fixture scheduling evidence to the previous business day.
    sqlx::query("UPDATE learning_cycle_units SET practice_last_success_day=practice_last_success_day-1,practice_last_day=practice_last_day-1,practice_next_day=practice_next_day-1 WHERE cycle_id=$1").bind(Uuid::parse_str(p["current_cycle"]["id"].as_str().unwrap()).unwrap()).execute(&pool).await.unwrap();
    let initial = questions(&f, &r).await;
    let review = open(&f, &p).await;
    assert_ne!(review["id"], r["id"]);
    let before = questions(&f, &review).await;
    let resumed = open(&f, &p).await;
    assert_eq!(resumed["id"], review["id"]);
    assert_eq!(before, questions(&f, &resumed).await);
    assert!(
        before["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["practice_kind"] == "review")
    );
    let rr = review["id"].as_str().unwrap();
    for _ in 0..4 {
        let qs = questions(&f, &review).await;
        let q = qs["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["answered"] == false)
            .unwrap();
        let previous = initial["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|previous| previous["prompt"] == q["prompt"])
            .unwrap();
        let old_options = previous["options"].as_array().unwrap();
        let old_position = old_options
            .iter()
            .position(|option| option["option_id"] == previous["feedback"]["correct_option_id"])
            .unwrap();
        let options = q["options"].as_array().unwrap();
        let spellings = |options: &[Value]| {
            let mut words: Vec<_> = options
                .iter()
                .map(|option| option["spelling"].clone())
                .collect();
            words.sort_unstable_by(|left, right| left.as_str().cmp(&right.as_str()));
            words
        };
        assert_eq!(spellings(options), spellings(old_options));
        let position = options
            .iter()
            .position(|option| option["spelling"] == old_options[old_position]["spelling"])
            .unwrap();
        assert_ne!(
            position, old_position,
            "cross-batch review must move the correct option"
        );
        let a = call(
            &f,
            "POST",
            &format!("/api/v1/me/learning-runs/{rr}/answers"),
            json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"answer":options[position]["option_id"]}),
        )
        .await;
        assert_eq!(a.0, 200, "{}", a.1);
        assert_eq!(a.1["is_correct"], true);
    }
    let state = call(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            p["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(state.1["mastery"]["mastered_count"], 4);
    let interval:Option<i32>=sqlx::query_scalar("SELECT min(practice_next_day-practice_last_success_day) FROM learning_cycle_units WHERE cycle_id=$1").bind(Uuid::parse_str(p["current_cycle"]["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(interval, Some(3));
    // A mastered unit no longer counts towards remaining coverage, but can
    // become due again and must still enable the plan's practice button.
    sqlx::query("UPDATE learning_cycle_units SET practice_last_success_day=practice_last_success_day-3,
                 practice_last_day=practice_last_day-3,practice_next_day=practice_next_day-3 WHERE cycle_id=$1")
        .bind(Uuid::parse_str(p["current_cycle"]["id"].as_str().unwrap()).unwrap())
        .execute(&pool).await.unwrap();
    let (status, page) = call(&f, "GET", "/api/v1/me/learning-plans", Value::Null).await;
    assert_eq!(status, 200, "{page}");
    let card = &page["items"][0];
    assert_eq!(card["mastery"]["due_count"], 4);
    assert_eq!(card["current_cycle"]["remaining_count"], 0);
    assert_eq!(card["today_available_count"], 4);
    assert_eq!(card["can_start"], true);
    let err = sqlx::raw_sql(include_str!(
        "../migrations/20261030050000_mastery_practice.down.sql"
    ))
    .execute(&pool)
    .await;
    assert!(err.is_err());
}

async fn assert_no_historical_retry(pool: PgPool, choice: bool) {
    let mut f = fixture(&pool).await;
    let entries = f.entries.clone();
    fixture_list(&mut f, &entries).await;
    let plan = mastery_plan(&f, "longterm", choice, 20).await;
    let run = open(&f, &plan).await;
    assert_eq!(
        run["target_count"], 4,
        "three other questions remain and the retry budget is open"
    );
    let page = questions(&f, &run).await;
    let question = &page["items"][0];
    let id: Uuid = serde_json::from_value(question["id"].clone()).unwrap();
    let wrong = if choice {
        historical_distractor(&pool, id).await;
        let correct: String = sqlx::query_scalar("SELECT answer_snapshot#>>'{choice,correct_option_id}' FROM learning_questions WHERE id=$1").bind(id).fetch_one(&pool).await.unwrap();
        question["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["option_id"].as_str().unwrap())
            .find(|option| *option != correct)
            .unwrap()
    } else {
        let original = sqlx::query_scalar("SELECT entry_id FROM learning_questions WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        wordlists_support::historical_run_entry(&pool, f.list, original, "historical").await;
        "wrong"
    };
    let (status, answer) = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(question, wrong),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["is_correct"], false);
    assert_eq!(answer["question"]["answered"], true);
    let retries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_questions WHERE retry_of=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retries, 0);
    assert_eq!(answer["run"]["target_count"], 4);
}

#[sqlx::test]
async fn mastery_retry_rejects_historical_target(pool: PgPool) {
    assert_no_historical_retry(pool, false).await;
}

#[sqlx::test]
async fn mastery_retry_rejects_historical_distractor(pool: PgPool) {
    assert_no_historical_retry(pool, true).await;
}

#[sqlx::test]
async fn mastery_retry_order_idempotency_and_hidden_answer_contract(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    let p = mastery_plan(&f, "longterm", true, 20).await;
    let r = open(&f, &p).await;
    let path = format!(
        "/api/v1/me/learning-runs/{}/answers",
        r["id"].as_str().unwrap()
    );
    let before = questions(&f, &r).await;
    let first = &before["items"][0];
    let out_of_order=call(&f,"POST",&path,json!({"idempotency_key":Uuid::now_v7(),"question_id":before["items"][1]["id"],"answer":"不确定"})).await;
    assert_eq!(out_of_order.0, 409);
    let body =
        json!({"idempotency_key":Uuid::now_v7(),"question_id":first["id"],"answer":"不确定"});
    let (a, b) = tokio::join!(
        call(&f, "POST", &path, body.clone()),
        call(&f, "POST", &path, body)
    );
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(b.0, 200, "{}", b.1);
    assert_eq!(a.1["answer_id"], b.1["answer_id"]);
    assert_eq!(a.1["run"]["target_count"], 5);
    let after = questions(&f, &r).await;
    let retry = &after["items"][4];
    assert_eq!(retry["practice_kind"], "retry");
    assert_eq!(retry["prompt"], first["prompt"]);
    assert!(retry["feedback"].is_null());
    assert_ne!(retry["options"], first["options"]);
    assert_eq!(after, questions(&f, &r).await);
    // Archiving a pending source must not permit shortening the required gap.
    sqlx::query("UPDATE lexicon_next.entries SET status='archived',lifecycle_revision=lifecycle_revision+1 WHERE id=$1")
        .bind(f.entries[1])
        .execute(&pool)
        .await
        .unwrap();
    let attempt=call(&f,"POST",&path,json!({"idempotency_key":Uuid::now_v7(),"question_id":after["items"][1]["id"],"answer":"不确定"})).await;
    assert_eq!(attempt.0, 409);
}
#[sqlx::test]
async fn mastery_small_batches_do_not_repeat_immediately_and_old_clients_are_gated(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::raw_sql(include_str!(
        "../migrations/20261030050000_mastery_practice.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261030050000_mastery_practice.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let p = mastery_plan(&f, "longterm", false, 20).await;
    let old_list = account_deletion_support::call(
        &f.state,
        &f.auth,
        "GET",
        "/api/v1/me/learning-plans",
        Value::Null,
    )
    .await;
    assert_eq!(old_list.0, 200);
    assert_eq!(old_list.1["items"], json!([]));
    let old_detail = account_deletion_support::call(
        &f.state,
        &f.auth,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            p["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(old_detail.0, 409);
    let old_cap = account_deletion_support::call(
        &f.state,
        &f.auth,
        "GET",
        "/api/v1/me/learning-capabilities",
        Value::Null,
    )
    .await;
    assert!(old_cap.1.get("practice_modes").is_none());
    let r = open(&f, &p).await;
    let qs = questions(&f, &r).await;
    let a=call(&f,"POST",&format!("/api/v1/me/learning-runs/{}/answers",r["id"].as_str().unwrap()),json!({"idempotency_key":Uuid::now_v7(),"question_id":qs["items"][0]["id"],"answer":"不确定"})).await;
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(a.1["run"]["state"], "completed");
    assert_eq!(a.1["run"]["target_count"], 1);
    assert_eq!(
        questions(&f, &r).await["items"].as_array().unwrap().len(),
        1
    );
}

#[sqlx::test]
async fn mastery_daily_caps_the_initial_queue_and_recovers_the_completed_day(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    let mut invalid = preview(&f);
    invalid["practice_mode"] = json!("mastery_v1");
    invalid["daily_question_count"] = json!(21);
    assert_eq!(
        call(&f, "POST", "/api/v1/me/learning-plans/preview", invalid)
            .await
            .0,
        400
    );
    let p = mastery_plan(&f, "daily", true, 20).await;
    let r = open(&f, &p).await;
    assert_eq!(r["target_count"], 4);
    let run = r["id"].as_str().unwrap();
    for _ in 0..4 {
        let qs = questions(&f, &r).await;
        let q = qs["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["answered"] == false)
            .unwrap();
        let correct:String=sqlx::query_scalar("SELECT answer_snapshot->'choice'->>'correct_option_id' FROM learning_questions WHERE id=$1").bind(Uuid::parse_str(q["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
        let a = call(
            &f,
            "POST",
            &format!("/api/v1/me/learning-runs/{run}/answers"),
            json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"answer":correct}),
        )
        .await;
        assert_eq!(a.0, 200, "{}", a.1);
    }
    let restored = open(&f, &p).await;
    assert_eq!(restored["id"], r["id"]);
    assert_eq!(restored["state"], "completed");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_completions WHERE run_id=$1")
            .bind(Uuid::parse_str(run).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    let state = call(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            p["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(state.1["can_start"], false);
    assert_eq!(state.1["status"], "today_completed");
    assert_eq!(state.1["mastery"]["mastered_count"], 0);
}

#[sqlx::test]
async fn mastery_invalidated_source_does_not_recover_an_unusable_active_run(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = seed_corpus(&pool, f.entries[0], 40, 800, 40000, "reopen", "备用").await;
    fixture_list(&mut f, &ids).await;
    let p = mastery_plan(&f, "longterm", false, 20).await;
    let first = open(&f, &p).await;
    sqlx::query("UPDATE lexicon_next.entries SET status='archived',lifecycle_revision=lifecycle_revision+1 WHERE id=$1")
        .bind(ids[0])
        .execute(&pool)
        .await
        .unwrap();
    let view = call(
        &f,
        "GET",
        &format!("/api/v1/me/learning-runs/{}", first["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(view.1["state"], "invalidated");
    let next = open(&f, &p).await;
    assert_ne!(next["id"], first["id"]);
    assert_eq!(next["state"], "active");
    assert_eq!(next["target_count"], 20);
    let old: String = sqlx::query_scalar("SELECT state FROM learning_runs WHERE id=$1")
        .bind(Uuid::parse_str(first["id"].as_str().unwrap()).unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(old, "invalidated");
}

async fn republish_same_fixture(pool: &PgPool, entry: Uuid) {
    wordlists_support::next::republish(pool, entry, |_| {}).await;
}
#[sqlx::test]
async fn mastery_refresh_sources_rebinds_republished_choices_without_losing_progress(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    let p = mastery_plan(&f, "longterm", true, 20).await;
    let r = open(&f, &p).await;
    let run = r["id"].as_str().unwrap();
    let qs = questions(&f, &r).await;
    let q = &qs["items"][0];
    let answer:String=sqlx::query_scalar("SELECT answer_snapshot->'choice'->>'correct_option_id' FROM learning_questions WHERE id=$1").bind(Uuid::parse_str(q["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    let accepted = call(
        &f,
        "POST",
        &format!("/api/v1/me/learning-runs/{run}/answers"),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"answer":answer}),
    )
    .await;
    assert_eq!(accepted.0, 200, "{}", accepted.1);
    republish_same_fixture(&pool, f.entries[1]).await;
    let state = call(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-plans/{}",
            p["task"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(state.1["status"], "source_blocked");
    let body = json!({"operation":"refresh_sources","after_cycle_id":p["current_cycle"]["id"],"expected_revision":p["task"]["revision"]});
    let refreshed = call(
        &f,
        "POST",
        &format!(
            "/api/v1/me/learning-plans/{}/cycles/preview",
            p["task"]["id"].as_str().unwrap()
        ),
        body,
    )
    .await;
    assert_eq!(
        refreshed.0, 200,
        "a restored publication must have a progress-preserving refresh path: {}",
        refreshed.1
    );
    assert_eq!(
        refreshed.1["preview"]["can_create"], true,
        "{}",
        refreshed.1
    );
    assert_eq!(refreshed.1["source_refresh"]["changed_content_count"], 0);
    let request = refresh_confirmation(&p, &refreshed.1, Uuid::now_v7());
    sqlx::raw_sql("CREATE FUNCTION fail_source_refresh() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation='refresh_sources' THEN RAISE EXCEPTION 'owned fixture rollback probe'; END IF; RETURN NEW; END $$; CREATE TRIGGER fail_source_refresh BEFORE INSERT ON learning_cycle_requests FOR EACH ROW EXECUTE FUNCTION fail_source_refresh();").execute(&pool).await.unwrap();
    let failed = call(&f, "POST", &cycle_path(&p), request.clone()).await;
    assert_eq!(failed.0, 500);
    let old_run: String = sqlx::query_scalar("SELECT state FROM learning_runs WHERE id=$1")
        .bind(Uuid::parse_str(run).unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(old_run, "active");
    sqlx::raw_sql("DROP TRIGGER fail_source_refresh ON learning_cycle_requests; DROP FUNCTION fail_source_refresh();").execute(&pool).await.unwrap();
    let fixed = call(&f, "POST", &cycle_path(&p), request.clone()).await;
    assert_eq!(fixed.0, 200, "{}", fixed.1);
    assert_eq!(fixed.1["id"], p["current_cycle"]["id"]);
    let preserved:(Uuid,i16)=sqlx::query_as("SELECT covered_answer_id,practice_success_days FROM learning_cycle_units WHERE id=(SELECT cycle_unit_id FROM learning_answers WHERE id=$1)").bind(Uuid::parse_str(accepted.1["answer_id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(
        preserved,
        (
            Uuid::parse_str(accepted.1["answer_id"].as_str().unwrap()).unwrap(),
            1
        )
    );
    let next = open(&f, &p).await;
    assert_eq!(next["target_count"], 3);
    assert_eq!(questions(&f, &next).await, questions(&f, &next).await);
    let replay = call(&f, "POST", &cycle_path(&p), request).await;
    assert_eq!(replay.0, 200);
    let still_active = call(
        &f,
        "GET",
        &format!("/api/v1/me/learning-runs/{}", next["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(still_active.1["state"], "active");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_cycles")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert!(
        sqlx::raw_sql(include_str!(
            "../migrations/20261030060000_mastery_source_refresh.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
}

fn cycle_path(p: &Value) -> String {
    format!(
        "/api/v1/me/learning-plans/{}/cycles",
        p["task"]["id"].as_str().unwrap()
    )
}
fn refresh_request(p: &Value) -> Value {
    json!({"operation":"refresh_sources","after_cycle_id":p["current_cycle"]["id"],"expected_revision":p["task"]["revision"]})
}
fn refresh_confirmation(p: &Value, preview: &Value, key: Uuid) -> Value {
    let mut body = refresh_request(p);
    body["preview_fingerprint"] = preview["preview"]["preview_fingerprint"].clone();
    body["idempotency_key"] = json!(key);
    body
}
async fn preview_source_refresh(f: &Fixture, p: &Value) -> Value {
    let r = call(
        f,
        "POST",
        &format!("{}/preview", cycle_path(p)),
        refresh_request(p),
    )
    .await;
    assert_eq!(r.0, 200, "{}", r.1);
    r.1
}
async fn extra_fruit_fixture(pool: &PgPool) {
    wordlists_support::next::published_entry(pool, "peach", &["桃子"]).await;
    sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,'peach','peach','noun',$1,'owned-fixture' FROM dictionary.datasets WHERE status='active'").bind(json!([{"glosses":["pink stone summer fruit"],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":"桃子"}]}])).execute(pool).await.unwrap();
}
#[sqlx::test]
async fn mastery_refresh_sources_restores_current_public_membership_but_never_renews_revoked_access(
    pool: PgPool,
) {
    sqlx::raw_sql(include_str!(
        "../migrations/20261030060000_mastery_source_refresh.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261030060000_mastery_source_refresh.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    sqlx::query("UPDATE wordlists SET state='published' WHERE id=$1")
        .bind(f.list)
        .execute(&pool)
        .await
        .unwrap();
    let (_, borrower) = account_deletion_support::setup_bound(&pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(borrower.subject)
    .execute(&pool)
    .await
    .unwrap();
    f.auth = borrower;
    let p = mastery_plan(&f, "longterm", true, 20).await;
    let r = open(&f, &p).await;
    sqlx::query("UPDATE wordlists SET state='draft' WHERE id=$1")
        .bind(f.list)
        .execute(&pool)
        .await
        .unwrap();
    let denied = preview_source_refresh(&f, &p).await;
    assert_eq!(denied["preview"]["can_create"], false);
    assert_eq!(denied["source_refresh"]["refreshed_count"], 0);
    sqlx::query("UPDATE wordlists SET state='published' WHERE id=$1")
        .bind(f.list)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE wordlist_items SET learning_membership_id=gen_random_uuid() WHERE wordlist_id=$1 AND entry_id=$2").bind(f.list).bind(f.entries[0]).execute(&pool).await.unwrap();
    sqlx::query("UPDATE lexicon.entries SET wordlist_archive_generation=wordlist_archive_generation+1 WHERE id=$1")
        .bind(f.entries[0])
        .execute(&pool)
        .await
        .unwrap();
    extra_fruit_fixture(&pool).await;
    sqlx::query("UPDATE lexicon_next.entries SET status='archived',lifecycle_revision=lifecycle_revision+1 WHERE id=$1")
        .bind(f.entries[3])
        .execute(&pool)
        .await
        .unwrap();
    let refreshed = preview_source_refresh(&f, &p).await;
    assert_eq!(refreshed["source_refresh"]["refreshed_count"], 3);
    assert_eq!(refreshed["source_refresh"]["unavailable_count"], 1);
    let fixed = call(
        &f,
        "POST",
        &cycle_path(&p),
        refresh_confirmation(&p, &refreshed, Uuid::now_v7()),
    )
    .await;
    assert_eq!(fixed.0, 200, "{}", fixed.1);
    assert_eq!(fixed.1["total_count"], 4);
    assert_eq!(fixed.1["blocked_count"], 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_cycle_units WHERE cycle_id=$1")
            .bind(Uuid::parse_str(p["current_cycle"]["id"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap(),
        4
    );
    let old = call(
        &f,
        "GET",
        &format!("/api/v1/me/learning-runs/{}", r["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(old.1["state"], "cancelled");
}
#[sqlx::test]
async fn mastery_refresh_sources_resets_only_changed_content_and_rejects_stale_confirmation(
    pool: PgPool,
) {
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    let p = mastery_plan(&f, "longterm", false, 20).await;
    let r = open(&f, &p).await;
    let qs = questions(&f, &r).await;
    let q = &qs["items"][0];
    assert_eq!(q["prompt"]["definition"], "苹果");
    let path = format!(
        "/api/v1/me/learning-runs/{}/answers",
        r["id"].as_str().unwrap()
    );
    let first = call(
        &f,
        "POST",
        &path,
        json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"answer":"apple"}),
    )
    .await;
    assert_eq!(first.0, 200, "{}", first.1);
    sqlx::query("UPDATE learning_cycle_units SET practice_success_days=2,practice_interval_step=3,practice_next_day=practice_next_day+13 WHERE covered_answer_id=$1").bind(Uuid::parse_str(first.1["answer_id"].as_str().unwrap()).unwrap()).execute(&pool).await.unwrap();
    let another = &qs["items"][1];
    let answer: String = sqlx::query_scalar(
        "SELECT answer_snapshot->'answers'->>0 FROM learning_questions WHERE id=$1",
    )
    .bind(Uuid::parse_str(another["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    let answered = call(
        &f,
        "POST",
        &path,
        json!({"idempotency_key":Uuid::now_v7(),"question_id":another["id"],"answer":answer}),
    )
    .await;
    assert_eq!(answered.0, 200, "{}", answered.1);
    wordlists_support::next::republish(&pool, f.entries[0], |d| {
        d["senses"][0]["definitions"][0]["text"] = json!("苹果的新释义")
    })
    .await;
    let before = preview_source_refresh(&f, &p).await;
    assert_eq!(before["source_refresh"]["changed_content_count"], 1);
    // A real republish invalidates the old live run. A later publication also
    // invalidates the preview without changing the already-recorded answer.
    wordlists_support::next::republish(&pool, f.entries[0], |draft| {
        draft["senses"][0]["definitions"][0]["text"] = json!("苹果的最终释义")
    })
    .await;
    let stale = call(
        &f,
        "POST",
        &cycle_path(&p),
        refresh_confirmation(&p, &before, Uuid::now_v7()),
    )
    .await;
    assert_eq!(stale.0, 409);
    let fresh = preview_source_refresh(&f, &p).await;
    let fixed = call(
        &f,
        "POST",
        &cycle_path(&p),
        refresh_confirmation(&p, &fresh, Uuid::now_v7()),
    )
    .await;
    assert_eq!(fixed.0, 200, "{}", fixed.1);
    let retained:(i16,i16,Uuid)=sqlx::query_as("SELECT practice_success_days,practice_interval_step,covered_answer_id FROM learning_cycle_units WHERE covered_answer_id=$1").bind(Uuid::parse_str(first.1["answer_id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(
        retained,
        (
            0,
            0,
            Uuid::parse_str(first.1["answer_id"].as_str().unwrap()).unwrap()
        )
    );
    let unchanged: i16 = sqlx::query_scalar(
        "SELECT practice_success_days FROM learning_cycle_units WHERE covered_answer_id=$1",
    )
    .bind(Uuid::parse_str(answered.1["answer_id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unchanged, 1);
    let next = open(&f, &p).await;
    let page = questions(&f, &next).await;
    assert_eq!(page["items"][0]["prompt"]["definition"], "苹果的最终释义");
    let old_prompt: String = sqlx::query_scalar(
        "SELECT prompt_snapshot->>'definition' FROM learning_questions WHERE id=$1",
    )
    .bind(Uuid::parse_str(q["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(old_prompt, "苹果");
}

#[sqlx::test]
async fn mastery_custom_targets_remain_distinct_and_keep_retry_identity(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(f.list)
        .execute(&pool)
        .await
        .unwrap();
    for n in 0..6 {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,$4)")
            .bind(f.list).bind(Uuid::now_v7()).bind(json!({"word":format!("custom-{n}"),"definition":format!("自定义{n}")})).bind(n).execute(&pool).await.unwrap();
    }
    let p = mastery_plan(&f, "longterm", true, 20).await;
    let run = open(&f, &p).await;
    assert_eq!(run["target_count"], 6);
    let before = questions(&f, &run).await;
    assert!(
        before["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["content_available"] == true && q.get("options").is_none())
    );
    let result = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(&before["items"][0], "不确定"),
    )
    .await;
    assert_eq!(result.0, 200, "{}", result.1);
    assert_eq!(result.1["run"]["target_count"], 7);
    let after = questions(&f, &run).await;
    let retry = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["practice_kind"] == "retry")
        .unwrap();
    assert_eq!(retry["content_available"], true);
    assert_eq!(retry["prompt"], before["items"][0]["prompt"]);
    let copied:bool=sqlx::query_scalar("SELECT retry.custom_item_id=original.custom_item_id AND retry.source_membership_id=original.source_membership_id AND retry.entry_id IS NULL FROM learning_questions retry JOIN learning_questions original ON original.id=retry.retry_of WHERE retry.id=$1")
        .bind(Uuid::parse_str(retry["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    assert!(copied);
    assert_eq!(questions(&f, &run).await, after);
}

#[sqlx::test]
async fn mastery_refresh_sources_preserves_distinct_custom_targets_and_old_snapshots(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(f.list)
        .execute(&pool)
        .await
        .unwrap();
    let items: Vec<_> = (0..3)
        .map(|n| {
            (
                Uuid::now_v7(),
                json!({"word":format!("custom-{n}"),"definition":format!("自定义{n}")}),
            )
        })
        .collect();
    for (position, (item, word)) in items.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,$4)")
            .bind(f.list).bind(item).bind(word).bind(position as i32).execute(&pool).await.unwrap();
    }
    let p = mastery_plan(&f, "longterm", true, 20).await;
    let run = open(&f, &p).await;
    let snapshot: Value = sqlx::query_scalar(
        "SELECT jsonb_agg(to_jsonb(q) ORDER BY position) FROM learning_questions q WHERE run_id=$1",
    )
    .bind(Uuid::parse_str(run["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(f.list)
        .execute(&pool)
        .await
        .unwrap();
    for (position, (item, word)) in items.iter().enumerate() {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$2,$3,$4)")
            .bind(f.list).bind(item).bind(word).bind(position as i32).execute(&pool).await.unwrap();
    }
    let preview = preview_source_refresh(&f, &p).await;
    assert_eq!(preview["source_refresh"]["refreshed_count"], 3);
    assert_eq!(preview["source_refresh"]["changed_content_count"], 0);
    let result = call(
        &f,
        "POST",
        &cycle_path(&p),
        refresh_confirmation(&p, &preview, Uuid::now_v7()),
    )
    .await;
    assert_eq!(result.0, 200, "{}", result.1);
    let preserved: Value = sqlx::query_scalar(
        "SELECT jsonb_agg(to_jsonb(q) ORDER BY position) FROM learning_questions q WHERE run_id=$1",
    )
    .bind(Uuid::parse_str(run["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(preserved, snapshot);
    let next = open(&f, &p).await;
    assert_ne!(next["id"], run["id"]);
    assert_eq!(next["target_count"], 3);
    assert!(
        questions(&f, &next).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["content_available"] == true)
    );
}

#[sqlx::test]
async fn refreshing_legacy_mastery_choices_to_spelling_updates_capability_guard(pool: PgPool) {
    let f = fixture(&pool).await;
    let p = mastery_plan(&f, "longterm", true, 20).await;
    sqlx::query("UPDATE learning_cycles SET generation_version='choice_algorithm_v1',grading_version='choice_id_v1' WHERE task_id=$1")
        .bind(Uuid::parse_str(p["task"]["id"].as_str().unwrap()).unwrap()).execute(&pool).await.unwrap();
    for entry in &f.entries[1..] {
        wordlists_support::next::set_archived(&pool, *entry, true).await;
    }
    let preview = preview_source_refresh(&f, &p).await;
    assert_eq!(preview["source_refresh"]["refreshed_count"], 1);
    let result = call(
        &f,
        "POST",
        &cycle_path(&p),
        refresh_confirmation(&p, &preview, Uuid::now_v7()),
    )
    .await;
    assert_eq!(result.0, 200, "{}", result.1);
    let path = format!(
        "/api/v1/me/learning-plans/{}",
        p["task"]["id"].as_str().unwrap()
    );
    assert_eq!(
        call_with_capabilities(&f, "GET", &path, Value::Null, "choice-v1,mastery-v1")
            .await
            .0,
        409
    );
    let run = open(&f, &p).await;
    let q = questions(&f, &run).await;
    assert!(q["items"][0].get("options").is_none());
    let answer = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(&q["items"][0], "apple"),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    assert_eq!(answer.1["is_correct"], true);
}

#[sqlx::test]
async fn direct_practice_scope_is_stable_when_choice_availability_reorders_targets(pool: PgPool) {
    const CAPS: &str =
        "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1";
    let f = fixture(&pool).await;
    let cloud = wordlists_support::next::published_entry(&pool, "cloud", &["云"]).await;
    let list = call_with_capabilities(&f, "POST", "/api/v1/me/wordlists", json!({
        "idempotency_key":Uuid::now_v7(),"name":"先拼写后单选的词表",
        "items":[{"entry_id":cloud,"private_note":""},{"entry_id":f.entries[0],"private_note":""}]
    }), CAPS).await;
    assert_eq!(list.0, 200, "{}", list.1);
    let preview_input = json!({"question_type":"choice_zh_to_en","choice_policy":"mixed_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[list.1["id"]],"daily_question_count":null,"schedule":null});
    let preview = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview_input.clone(),
        CAPS,
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 2);
    let mut input = preview_input.clone();
    input["reuse_active"] = json!(true);
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("保持学习进度");
    input["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let plan =
        call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input.clone(), CAPS).await;
    assert_eq!(plan.0, 200, "{}", plan.1);
    let task: Uuid = plan.1["task"]["id"].as_str().unwrap().parse().unwrap();
    let choice_units: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycle_units u JOIN learning_cycles c ON c.id=u.cycle_id WHERE c.task_id=$1 AND u.answer_snapshot ? 'choice'")
        .bind(task).fetch_one(&pool).await.unwrap();
    assert_eq!(choice_units, 1);
    sqlx::query("UPDATE lexicon_next.entries SET status='archived',lifecycle_revision=lifecycle_revision+1 WHERE id=$1")
        .bind(f.entries[1])
        .execute(&pool)
        .await
        .unwrap();
    let changed = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        preview_input,
        CAPS,
    )
    .await;
    assert_eq!(changed.0, 200, "{}", changed.1);
    assert_eq!(changed.1["eligible_count"], 2);
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = changed.1["preview_fingerprint"].clone();
    let reused = call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input, CAPS).await;
    assert_eq!(reused.0, 200, "{}", reused.1);
    assert_eq!(
        reused.1["task"]["id"], plan.1["task"]["id"],
        "Losing only distractors must not replace the same learning scope"
    );
}

#[sqlx::test]
async fn direct_meaning_choice_resumes_the_matching_unfinished_legacy_run(pool: PgPool) {
    const CAPS: &str = "choice-v1,choice-en-to-zh-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1";
    let f = fixture(&pool).await;
    let mut input = json!({"question_type":"choice_zh_to_en","choice_policy":"strict_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
    let p = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        CAPS,
    )
    .await;
    assert!(p.0 == 200 && p.1["can_create"] == true, "{}", p.1);
    let mut legacy = input.clone();
    legacy["reuse_active"] = json!(true);
    legacy["idempotency_key"] = json!(Uuid::now_v7());
    legacy["name"] = json!("续答原单选");
    legacy["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let first = call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", legacy, CAPS).await;
    assert_eq!(first.0, 200, "{}", first.1);
    let run = open(&f, &first.1).await;

    input["question_type"] = json!("choice_en_to_zh");
    let p = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        CAPS,
    )
    .await;
    assert!(p.0 == 200 && p.1["can_create"] == true, "{}", p.1);
    input["reuse_active"] = json!(true);
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("新单选");
    input["preview_fingerprint"] = p.1["preview_fingerprint"].clone();
    let resumed =
        call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input.clone(), CAPS).await;
    assert_eq!(resumed.0, 200, "{}", resumed.1);
    assert_eq!(resumed.1["current_run"]["id"], run["id"]);
    assert_eq!(resumed.1["task"]["id"], first.1["task"]["id"]);

    let qs = questions(&f, &run).await;
    let q = &qs["items"][0];
    let correct = q["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["spelling"] == "apple")
        .unwrap();
    let graded = call_with_capabilities(
        &f,
        "POST",
        &format!(
            "/api/v1/me/learning-runs/{}/answers",
            run["id"].as_str().unwrap()
        ),
        learning_tasks_support::answer_body(q, correct["option_id"].as_str().unwrap()),
        CAPS,
    )
    .await;
    assert_eq!(graded.0, 200, "{}", graded.1);
    assert_eq!(graded.1["run"]["state"], "completed");
    input["idempotency_key"] = json!(Uuid::now_v7());
    let created =
        call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input, CAPS).await;
    assert_eq!(created.0, 200, "{}", created.1);
    assert_eq!(created.1["task"]["question_type"], "choice_en_to_zh");
    assert_ne!(created.1["task"]["id"], first.1["task"]["id"]);
}

async fn begin_configured_practice(f: &Fixture, mut input: Value, caps: &str) -> Value {
    let preview = call_with_capabilities(
        f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        caps,
    )
    .await;
    assert!(
        preview.0 == 200 && preview.1["can_create"] == true,
        "{}",
        preview.1
    );
    input["reuse_active"] = json!(true);
    input["name"] = json!("练习音频与可答性");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let result = call_with_capabilities(f, "POST", "/api/v1/me/learning-plans", input, caps).await;
    assert_eq!(result.0, 200, "{}", result.1);
    result.1
}

const ACTIVE_CHOICE_CAPS: &str = "choice-v1,choice-en-to-zh-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1";

async fn open_configured_practice(f: &Fixture, plan: &Value) -> Value {
    let task = &plan["task"];
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        task["id"].as_str().unwrap()
    );
    let run = call_with_capabilities(f, "POST", &path, json!({"idempotency_key":Uuid::now_v7(),"expected_revision":task["revision"],"after_run_id":null}), ACTIVE_CHOICE_CAPS).await;
    assert_eq!(run.0, 200, "{}", run.1);
    run.1
}

#[sqlx::test]
async fn active_choice_practice_does_not_resume_an_unanswerable_legacy_batch(pool: PgPool) {
    let f = fixture(&pool).await;
    let mut input = json!({"question_type":"choice_zh_to_en","choice_policy":"mixed_tiered_v1","task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
    let old = begin_configured_practice(&f, input.clone(), ACTIVE_CHOICE_CAPS).await;
    let run = open_configured_practice(&f, &old).await;
    assert_eq!(run["target_count"], 1);
    let board = || {
        call_with_capabilities(
            &f,
            "GET",
            "/api/v1/me/study-overview",
            Value::Null,
            ACTIVE_CHOICE_CAPS,
        )
    };
    for _ in 0..2 {
        let (status, page) = board().await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(page["featured"]["run_id"], run["id"], "{page}");
    }
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let (status, page) = board().await;
    assert_eq!(status, 200, "{page}");
    assert!(page["featured"].is_null(), "{page}");
    let path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let qs = call_with_capabilities(&f, "GET", &path, Value::Null, ACTIVE_CHOICE_CAPS).await;
    assert_eq!(qs.0, 200, "{}", qs.1);
    assert_eq!(qs.1["items"][0]["content_available"], false);
    input["question_type"] = json!("choice_en_to_zh");
    let next = begin_configured_practice(&f, input, ACTIVE_CHOICE_CAPS).await;
    assert_ne!(next["task"]["id"], old["task"]["id"]);
    assert_eq!(next["task"]["question_type"], "choice_en_to_zh");
}

#[sqlx::test]
async fn meaning_choice_run_only_accepts_handwriting_on_its_spelling_fallback(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = call_with_capabilities(&f, "POST", "/api/v1/me/wordlists", json!({
        "idempotency_key":Uuid::now_v7(),"name":"英选中文和手写拼写",
        "items":[{"entry_id":f.entries[0],"private_note":""},{"item_id":Uuid::now_v7(),"custom_word":{"word":"teach","definition":"教；教授"},"private_note":""}]
    }), ACTIVE_CHOICE_CAPS).await;
    assert_eq!(list.0, 200, "{}", list.1);
    let plan = begin_configured_practice(&f, json!({"question_type":"choice_en_to_zh","choice_policy":"mixed_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[list.1["id"]],"daily_question_count":null,"schedule":null}), ACTIVE_CHOICE_CAPS).await;
    let run = open_configured_practice(&f, &plan).await;
    assert_eq!(run["question_type"], "choice_en_to_zh");
    let path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let (status, page) =
        call_with_capabilities(&f, "GET", &path, Value::Null, ACTIVE_CHOICE_CAPS).await;
    assert_eq!(status, 200, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let choice = &items[0];
    let spelling = &items[1];
    assert_eq!(choice["meaning_choice"]["spelling"], "apple");
    assert_eq!(spelling["prompt"]["definition"], "教；教授");
    let explanation = format!(
        "{path}/{}/choice-explanation",
        spelling["id"].as_str().unwrap()
    );
    assert_eq!(
        call_with_capabilities(&f, "GET", &explanation, Value::Null, ACTIVE_CHOICE_CAPS)
            .await
            .0,
        404
    );
    let ink = json!({"strokes":[[{"x":10,"y":10,"t":0},{"x":15,"y":25,"t":42}]]});
    let caps = format!("{ACTIVE_CHOICE_CAPS},handwriting-v1,unified-spelling-v1");
    let choice_ink = format!("{path}/{}/handwriting", choice["id"].as_str().unwrap());
    let spelling_ink = format!("{path}/{}/handwriting", spelling["id"].as_str().unwrap());
    assert_eq!(
        call_with_capabilities(&f, "POST", &choice_ink, ink.clone(), &caps)
            .await
            .0,
        409
    );
    assert_eq!(
        call_with_capabilities(&f, "POST", &spelling_ink, ink.clone(), &caps)
            .await
            .0,
        409
    );
    let correct = choice["meaning_choice"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["definition"] == "苹果")
        .unwrap()["option_id"]
        .as_str()
        .unwrap();
    let submitted = call_with_capabilities(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(choice, correct),
        &caps,
    )
    .await;
    assert_eq!(submitted.0, 200, "{}", submitted.1);
    assert_eq!(submitted.1["is_correct"], true);
    let recognized = call_with_capabilities(&f, "POST", &spelling_ink, ink, &caps).await;
    // The isolated fixture has no recognizer: 503 demonstrates the request passed authorization.
    assert_eq!(recognized.0, 503, "{}", recognized.1);
}

#[sqlx::test]
async fn active_choice_practice_cannot_sign_prompt_audio_after_run_invalidation(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let (_, asset) = publish_form_recording(&pool, &mut f).await;
    let item = Uuid::now_v7();
    let list = call_with_capabilities(&f, "POST", "/api/v1/me/wordlists", json!({
        "idempotency_key":Uuid::now_v7(),"name":"混合音频权限",
        "items":[{"entry_id":f.entries[0],"private_note":""},{"item_id":item,"custom_word":{"word":"teach","definition":"教；教授"},"private_note":""}]
    }), ACTIVE_CHOICE_CAPS).await;
    assert_eq!(list.0, 200, "{}", list.1);
    let plan = begin_configured_practice(&f, json!({"question_type":"choice_en_to_zh","choice_policy":"mixed_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[list.1["id"]],"daily_question_count":null,"schedule":null}), ACTIVE_CHOICE_CAPS).await;
    let run = open_configured_practice(&f, &plan).await;
    let run_path = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let question_path = format!("{run_path}/questions");
    let page =
        call_with_capabilities(&f, "GET", &question_path, Value::Null, ACTIVE_CHOICE_CAPS).await;
    assert_eq!(page.0, 200, "{}", page.1);
    let item_id = page.1["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["meaning_choice"]["spelling"] == "apple")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let audio_path = format!("{question_path}/{item_id}/audio?accent=uk");
    let audio =
        call_with_capabilities(&f, "GET", &audio_path, Value::Null, ACTIVE_CHOICE_CAPS).await;
    assert_eq!(audio.0, 200, "{}", audio.1);
    assert_eq!(audio.1["audio"]["asset_id"], json!(asset));
    sqlx::query("UPDATE wordlist_items SET custom_word=$2 WHERE item_id=$1")
        .bind(item)
        .bind(json!({"word":"teach","definition":"当老师"}))
        .execute(&pool)
        .await
        .unwrap();
    let invalidated =
        call_with_capabilities(&f, "GET", &run_path, Value::Null, ACTIVE_CHOICE_CAPS).await;
    assert_eq!(invalidated.0, 200, "{}", invalidated.1);
    assert_eq!(invalidated.1["state"], "invalidated");
    let forbidden =
        call_with_capabilities(&f, "GET", &audio_path, Value::Null, ACTIVE_CHOICE_CAPS).await;
    assert_eq!(forbidden.0, 403, "{}", forbidden.1);
}

#[sqlx::test]
async fn mixed_open_fallback_records_eligible_spelling_memory_only(pool: PgPool) {
    const CAPS: &str =
        "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1";
    let mut f = fixture(&pool).await;
    f.state.learning_memory_enabled = true;
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled) VALUES($1,true)")
        .bind(f.auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let list = call_with_capabilities(&f, "POST", "/api/v1/me/wordlists", json!({
        "idempotency_key":Uuid::now_v7(),"name":"平台拼写与自定义拼写",
        "items":[{"entry_id":f.entries[0],"private_note":""},{"item_id":Uuid::now_v7(),"custom_word":{"word":"teach","definition":"教；教授"},"private_note":""}]
    }), CAPS).await;
    assert_eq!(list.0, 200, "{}", list.1);
    let mut input = json!({"question_type":"choice_zh_to_en","choice_policy":"mixed_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[list.1["id"]],"daily_question_count":null,"schedule":null});
    let preview = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        CAPS,
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["eligible_count"], 2);
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["name"] = json!("开练时回退仍记录实际拼写");
    input["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let plan = call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input, CAPS).await;
    assert_eq!(plan.0, 200, "{}", plan.1);
    let task: Uuid = plan.1["task"]["id"].as_str().unwrap().parse().unwrap();
    let choice_units: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycle_units u JOIN learning_cycles c ON c.id=u.cycle_id WHERE c.task_id=$1 AND u.answer_snapshot ? 'choice'")
        .bind(task).fetch_one(&pool).await.unwrap();
    assert_eq!(choice_units, 1);
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let opened = call_with_capabilities(
        &f,
        "POST",
        &format!("/api/v1/me/learning-plans/{task}/runs"),
        learning_tasks_support::start_body(None),
        CAPS,
    )
    .await;
    assert_eq!(opened.0, 200, "{}", opened.1);
    let run = opened.1;
    let page = call_with_capabilities(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        ),
        Value::Null,
        CAPS,
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.1);
    assert_eq!(page.1["items"].as_array().unwrap().len(), 2);
    for q in page.1["items"].as_array().unwrap() {
        assert!(q.get("options").is_none());
        let text = match q["prompt"]["definition"].as_str().unwrap() {
            "苹果" => "apple",
            "教；教授" => "teach",
            other => panic!("unexpected owned fixture: {other}"),
        };
        let answered = call_with_capabilities(
            &f,
            "POST",
            &learning_tasks_support::answer_path(&run),
            learning_tasks_support::answer_body(q, text),
            CAPS,
        )
        .await;
        assert_eq!(answered.0, 200, "{}", answered.1);
        assert_eq!(answered.1["is_correct"], true);
    }
    let memories: Vec<Uuid> =
        sqlx::query_scalar("SELECT entry_id FROM learning_memories WHERE user_id=$1")
            .bind(f.auth.subject)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        memories,
        vec![f.entries[0]],
        "Only the eligible platform spelling may enter memory"
    );
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM learning_memory_events WHERE user_id=$1 AND effect='initial_correct'",
    )
    .bind(f.auth.subject)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 1);
}

#[sqlx::test]
async fn a_learning_plan_with_follow_along_presents_all_selected_question_types(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let targets = f.entries[..3].to_vec();
    fixture_list(&mut f, &targets).await;
    publish_test_read_aloud_demo(&pool, targets[0]).await;
    enable_test_read_aloud(&mut f);

    let caps = format!("{ACTIVE_CHOICE_CAPS},mixed-follow-along-v1");
    let mut input = json!({
        "question_type":"choice_en_to_zh","choice_policy":"mixed_tiered_v1",
        "follow_along_mode":"mixed_v1","practice_mode":"mastery_v1",
        "task_type":"daily","wordlist_ids":[f.list],"daily_question_count":3,"schedule":null
    });
    let preview = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
        &caps,
    )
    .await;
    assert_eq!(preview.0, 200, "{}", preview.1);
    assert_eq!(preview.1["can_create"], true, "{}", preview.1);
    input["name"] = json!("每日混合任务");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = preview.1["preview_fingerprint"].clone();
    let created =
        call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input, &caps).await;
    assert_eq!(created.0, 200, "{}", created.1);
    let plan = created.1;
    assert_eq!(
        plan["question_types"],
        json!(["spelling_zh_to_en", "choice_en_to_zh", "follow_along"])
    );
    let task = &plan["task"];
    let task_path = format!("/api/v1/me/learning-plans/{}", task["id"].as_str().unwrap());
    let unsupported =
        call_with_capabilities(&f, "GET", &task_path, Value::Null, ACTIVE_CHOICE_CAPS).await;
    assert_eq!(unsupported.0, 404, "{}", unsupported.1);
    let legacy_page = call_with_capabilities(
        &f,
        "GET",
        "/api/v1/me/learning-plans",
        Value::Null,
        ACTIVE_CHOICE_CAPS,
    )
    .await;
    assert_eq!(legacy_page.1["items"], json!([]));
    let run = call_with_capabilities(
        &f, "POST", &format!("{task_path}/runs"),
        json!({"idempotency_key":Uuid::now_v7(),"expected_revision":task["revision"],"after_run_id":null}),
        &caps,
    ).await;
    assert_eq!(run.0, 200, "{}", run.1);
    let (_, page) = call_with_capabilities(
        &f,
        "GET",
        &format!(
            "/api/v1/me/learning-runs/{}/questions",
            run.1["id"].as_str().unwrap()
        ),
        Value::Null,
        &caps,
    )
    .await;
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{page}");
    assert_eq!(items[0]["follow_along"]["word"], "apple");
    assert!(items[1]["meaning_choice"]["options"].is_array(), "{page}");
    assert_eq!(items[2]["prompt"]["definition"], "橙子");
    let answers = learning_tasks_support::answer_path(&run.1);
    let skipped = call_with_capabilities(
        &f,
        "POST",
        &answers,
        json!({"idempotency_key":Uuid::now_v7(),"question_id":items[0]["id"],
            "answer":"","follow_along_attempt_id":null}),
        &caps,
    )
    .await;
    assert_eq!(skipped.0, 200, "{}", skipped.1);
    let correct = items[1]["meaning_choice"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["definition"] == "香蕉")
        .unwrap()["option_id"]
        .as_str()
        .unwrap();
    for (question, answer) in [(&items[1], correct), (&items[2], "orange")] {
        let result = call_with_capabilities(
            &f,
            "POST",
            &answers,
            learning_tasks_support::answer_body(question, answer),
            &caps,
        )
        .await;
        assert_eq!(result.0, 200, "{}", result.1);
        assert_eq!(result.1["is_correct"], true, "{}", result.1);
    }

    // Banana becomes eligible for speech. This must not turn the already
    // practised orange spelling target into a different question type.
    publish_test_read_aloud_demo(&pool, targets[1]).await;
    let refresh = call_with_capabilities(
        &f,
        "POST",
        &format!("{}/preview", cycle_path(&plan)),
        refresh_request(&plan),
        &caps,
    )
    .await;
    assert_eq!(refresh.0, 200, "{}", refresh.1);
    let applied = call_with_capabilities(
        &f,
        "POST",
        &cycle_path(&plan),
        refresh_confirmation(&plan, &refresh.1, Uuid::now_v7()),
        &caps,
    )
    .await;
    assert_eq!(applied.0, 200, "{}", applied.1);
    let current_cycle: Uuid = serde_json::from_value(plan["current_cycle"]["id"].clone()).unwrap();
    let (speech, choice, success_days): (bool, bool, i16) = sqlx::query_as(
        "SELECT answer_snapshot ? 'follow_along', answer_snapshot ? 'choice', practice_success_days
         FROM learning_cycle_units WHERE cycle_id=$1 AND entry_id=$2",
    )
    .bind(current_cycle)
    .bind(targets[2])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((speech, choice, success_days), (false, false, 1));
}

fn enable_test_read_aloud(f: &mut Fixture) {
    let config = tsz_rust::speech::AzureSpeechConfig::from_pairs([
        ("AZURE_SPEECH_ENABLED".into(), "true".into()),
        ("AZURE_SPEECH_KEY".into(), "unused-in-plan-tests".into()),
        ("AZURE_SPEECH_REGION".into(), "eastus".into()),
    ])
    .unwrap()
    .unwrap();
    f.state.follow_along_speech = Some(std::sync::Arc::new(config.build_follow_along().unwrap()));
}

async fn publish_test_read_aloud_demo(pool: &PgPool, entry: Uuid) {
    let actor = wordlists_support::admin(pool).await;
    let asset = Uuid::now_v7();
    let object_key = format!("fixtures/{asset}.mp3");
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,'en-GB','female','fixture.mp3',$3)")
        .bind(asset).bind(object_key).bind(actor).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO lexicon_next.audio_asset_references(entry_id,asset_id) VALUES($1,$2)")
        .bind(entry)
        .bind(asset)
        .execute(pool)
        .await
        .unwrap();
    wordlists_support::next::republish(pool, entry, |draft| {
        draft["form_editor"]["contents"][0]["regional_variants"]["uk"]["pronunciations"][0]
            ["audio_assets"] = json!([{"id":asset,"locale":"en-GB","gender":"female",
                "content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,
                "original_name":"fixture.mp3","created_at":"2026-12-06T00:00:00Z"}]);
    })
    .await;
}

const STRUCTURED_CAPS: &str = "practice-display-v1,choice-v1,choice-en-to-zh-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,multi-select-v1,wordlist-meanings-v1,multiselect-diagnostics-v1";

async fn structured_request(f: &Fixture, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = call_with_capabilities(f, method, path, body, STRUCTURED_CAPS).await;
    assert_eq!(status, 200, "{method} {path}: {value}");
    value
}

// The sport readings help recall the headwords. Only the shirt and plant readings are published as options.
async fn seed_cricket_semantics(pool: &PgPool) {
    let dataset: i64 =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status='active'")
            .fetch_one(pool)
            .await
            .unwrap();
    for (word, senses) in [
        (
            "cricket",
            vec![
                (
                    "板球",
                    "outdoor team bat and ball game",
                    "competitive sport",
                ),
                ("蟋蟀", "jumping chirping six-legged animal", "insect"),
            ],
        ),
        (
            "polo",
            vec![
                (
                    "马球衫",
                    "collared short sleeve shirt",
                    "manufactured object",
                ),
                (
                    "马球",
                    "equestrian match played with long mallets",
                    "competitive sport",
                ),
            ],
        ),
        (
            "squash",
            vec![
                (
                    "西葫芦植株",
                    "courgette cultivated for its edible produce",
                    "flowering plant",
                ),
                (
                    "壁球",
                    "indoor racquet match on a walled court",
                    "competitive sport",
                ),
            ],
        ),
    ] {
        let meanings: Vec<_> = senses.iter().map(|(zh,en,parent)| {
            let topic = if matches!(*parent, "flowering plant" | "insect") { "field-ecology" } else { "ball-games" };
            json!({
                "glosses":[en],"hypernyms":[{"word":parent}],"translations":[{"code":"zh","word":zh}],"topics":[topic]
            })
        }).collect();
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) VALUES($1,$2,$2,'noun',$3,'structured-practice-test')")
            .bind(dataset).bind(word).bind(json!(meanings)).execute(pool).await.unwrap();
    }
}
async fn structured_cricket_list(pool: &PgPool, f: &Fixture) -> Value {
    seed_cricket_semantics(pool).await;
    let cricket =
        wordlists_support::next::published_entry(pool, "cricket", &["板球", "蟋蟀"]).await;
    wordlists_support::next::republish(pool,cricket,|draft| {
        let grammar=Uuid::now_v7();
        draft["grammar_structures"]=json!([{"id":grammar,"part_of_speech":"noun","sub_pos":draft["senses"][0]["sub_pos"],"variants":[{"id":Uuid::now_v7(),"locale":"en","content":{"version":2,"text":"cricket","annotations":[]}}]}]);
        for sense in draft["senses"].as_array_mut().unwrap() {
            for definition in sense["definitions"].as_array_mut().unwrap() {
                definition.as_object_mut().unwrap().remove("grammar_unbound");
                definition["grammar_structure_id"]=json!(grammar);
            }
        }
    }).await;
    wordlists_support::next::published_entry(pool, "polo", &["马球衫"]).await;
    wordlists_support::next::published_entry(pool, "squash", &["西葫芦植株"]).await;
    let (status, list) = call(
        f,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&[cricket]),
    )
    .await;
    assert_eq!(status, 200, "{list}");
    list["id"].clone()
}

#[sqlx::test]
async fn daily_structured_coverage_reserves_separate_days_for_a_shared_structure(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let mut input = json!({
        "task_type":"daily", "wordlist_ids":[list], "daily_question_count":2,
        "question_type":"multi_select_en_to_zh", "choice_policy":"strict_tiered_v1",
    });
    let preview_path = "/api/v1/me/learning-plans/preview";
    let preview = structured_request(&f, "POST", preview_path, input.clone()).await;
    let today: chrono::NaiveDate = serde_json::from_value(preview["business_day"].clone()).unwrap();
    let tomorrow = today.succ_opt().unwrap();

    input["schedule"] = json!({"start_date":today,"end_date":today});
    let short = structured_request(&f, "POST", preview_path, input.clone()).await;
    assert_eq!(short["eligible_count"], 2, "{short}");
    assert_eq!(short["estimated_learning_days"], 2, "{short}");
    assert_eq!(short["can_create"], false, "{short}");

    let mut rejected_input = input.clone();
    rejected_input["name"] = json!("分日练习");
    rejected_input["idempotency_key"] = json!(Uuid::now_v7());
    rejected_input["preview_fingerprint"] = short["preview_fingerprint"].clone();
    let create_path = "/api/v1/me/learning-plans";
    let (status, rejected) =
        call_with_capabilities(&f, "POST", create_path, rejected_input, STRUCTURED_CAPS).await;
    assert_eq!(status, 400, "{rejected}");

    input["schedule"]["end_date"] = json!(tomorrow);
    let preview = structured_request(&f, "POST", preview_path, input.clone()).await;
    assert_eq!(preview["can_create"], true, "{preview}");
    input["name"] = json!("分日练习");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(&f, "POST", create_path, input).await;
    assert_eq!(plan["today_available_count"], 1, "{plan}");
    assert_eq!(plan["estimated_learning_days"], 2, "{plan}");
    assert_eq!(plan["schedule_at_risk"], false, "{plan}");
    let task_id: Uuid = serde_json::from_value(plan["task"]["id"].clone()).unwrap();
    let task_path = format!("/api/v1/me/learning-plans/{task_id}");
    let run_path = format!("{task_path}/runs");
    let start = |after: Value| {
        json!({
            "idempotency_key":Uuid::now_v7(),
            "expected_revision":plan["task"]["revision"], "after_run_id":after,
        })
    };
    let first = structured_request(&f, "POST", &run_path, start(Value::Null)).await;
    assert_eq!(first["target_count"], 1, "{first}");
    let active = structured_request(&f, "GET", &task_path, Value::Null).await;
    assert_eq!(active["estimated_learning_days"], 2, "{active}");

    let questions_path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        first["id"].as_str().unwrap()
    );
    let questions = structured_request(&f, "GET", &questions_path, Value::Null).await;
    let question = &questions["items"][0];
    let choices: Vec<_> = question["multi_select"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀")))
        .map(|o| o["option_id"].clone())
        .collect();
    assert_eq!(choices.len(), 2);
    let answer = structured_request(
        &f, "POST", &learning_tasks_support::answer_path(&first),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":question["id"],"selected_option_ids":choices}),
    ).await;
    assert_eq!(answer["is_correct"], true, "{answer}");
    let completed_day = structured_request(&f, "GET", &task_path, Value::Null).await;
    assert_eq!(completed_day["today_available_count"], 0, "{completed_day}");
    assert_eq!(
        completed_day["estimated_learning_days"], 1,
        "{completed_day}"
    );
    assert_eq!(completed_day["estimate_from_day"], json!(tomorrow));

    // Shift the isolated first-day facts back by one business day to open the second batch.
    sqlx::query("UPDATE learning_runs SET business_day=business_day-1,window_start=window_start-interval '1 day',window_end=window_end-interval '1 day',expires_at=expires_at-interval '1 day' WHERE task_id=$1")
        .bind(task_id).execute(&pool).await.unwrap();
    sqlx::query("UPDATE learning_completions SET business_day=business_day-1,completed_at=completed_at-interval '1 day' WHERE task_id=$1")
        .bind(task_id).execute(&pool).await.unwrap();
    let second = structured_request(&f, "POST", &run_path, start(first["id"].clone())).await;
    assert_eq!(second["target_count"], 1, "{second}");
    let second_id: Uuid = serde_json::from_value(second["id"].clone()).unwrap();
    let first_id: Uuid = serde_json::from_value(first["id"].clone()).unwrap();
    let distinct_targets: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT cycle_unit_id) FROM learning_questions WHERE run_id IN ($1,$2)",
    )
    .bind(first_id)
    .bind(second_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(distinct_targets, 2);
}

#[sqlx::test]
async fn structured_selection_is_graded_once_and_changes_the_next_due_skill(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    for policy in ["strict_tiered_v1", "mixed_tiered_v1"] {
        let mut input = json!({"task_type":"longterm","wordlist_ids":[list],"daily_question_count":null,"schedule":null,"question_type":"multi_select_en_to_zh","choice_policy":policy,"practice_mode":"mastery_v1"});
        let preview = structured_request(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            input.clone(),
        )
        .await;
        assert_eq!(preview["eligible_count"], 2, "{preview}");
        input["idempotency_key"] = json!(Uuid::now_v7());
        input["name"] = json!("结构释义");
        input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
        let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", input).await;
        let task = plan["task"]["id"].as_str().unwrap();
        let plan_path = format!("/api/v1/me/learning-plans/{task}");
        assert_eq!(
            call_with_capabilities(&f, "GET", &plan_path, Value::Null, ACTIVE_CHOICE_CAPS)
                .await
                .0,
            409
        );
        let run_path = format!("{plan_path}/runs");
        let start = || json!({"idempotency_key":Uuid::now_v7(),"expected_revision":plan["task"]["revision"],"after_run_id":null});
        let run = structured_request(&f, "POST", &run_path, start()).await;
        let get_path = format!(
            "/api/v1/me/learning-runs/{}/questions",
            run["id"].as_str().unwrap()
        );
        let before = structured_request(&f, "GET", &get_path, Value::Null).await;
        assert_eq!(before["items"].as_array().unwrap().len(), 1);
        let question = &before["items"][0];
        assert_eq!(question["multi_select"]["text"], "cricket");
        assert!(question["feedback"].is_null());
        let options = question["multi_select"]["options"].as_array().unwrap();
        assert!(
            options.iter().all(|o| o["pos_label"]
                .as_str()
                .is_some_and(|label| label.contains("名词"))),
            "{options:?}"
        );
        assert_eq!(
            options
                .iter()
                .map(|option| option["definition"].as_str().unwrap())
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from(["板球", "蟋蟀", "马球衫", "西葫芦植株"])
        );
        let mut selected: Vec<_> = options
            .iter()
            .filter(|o| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀")))
            .map(|o| o["option_id"].clone())
            .collect();
        assert_eq!(selected.len(), 2);
        let answer_path = learning_tasks_support::answer_path(&run);
        let key = Uuid::now_v7();
        let body = |choices: &[Value]| json!({"idempotency_key":key,"question_id":question["id"],"selected_option_ids":choices});
        let receipt = structured_request(&f, "POST", &answer_path, body(&selected)).await;
        assert_eq!(receipt["is_correct"], true, "{receipt}");
        selected.reverse();
        let replay = structured_request(&f, "POST", &answer_path, body(&selected)).await;
        assert_eq!(replay["answer_id"], receipt["answer_id"]);
        let restored = structured_request(&f, "GET", &get_path, Value::Null).await;
        assert_eq!(
            restored["items"][0]["feedback"]["correct_option_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            restored["items"][0]["multi_select"],
            question["multi_select"]
        );
        let cycle: Uuid = plan["current_cycle"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        sqlx::query("UPDATE learning_cycle_units SET practice_last_success_day=practice_last_success_day-1,practice_last_day=practice_last_day-1,practice_next_day=practice_next_day-1 WHERE cycle_id=$1 AND covered_answer_id IS NOT NULL")
            .bind(cycle).execute(&pool).await.unwrap();
        let review = structured_request(&f, "POST", &run_path, start()).await;
        let qs = structured_request(
            &f,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                review["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        assert_eq!(qs["items"][0]["practice_kind"], "review", "{qs}");
        assert_eq!(
            qs["items"][0]["multi_select"].is_object(),
            policy == "strict_tiered_v1",
            "{qs}"
        );
        if policy == "mixed_tiered_v1" {
            assert!(qs["items"][0]["prompt"].is_object());
            let spelling = structured_request(
                &f,
                "POST",
                &learning_tasks_support::answer_path(&review),
                learning_tasks_support::answer_body(&qs["items"][0], "cricket"),
            )
            .await;
            assert_eq!(spelling["is_correct"], true, "{spelling}");
            // A stale distractor must invalidate the issued multi-select, but not prevent a
            // fresh, permitted spelling attempt for the other uncovered sense in this plan.
            let retired: Uuid =
                sqlx::query_scalar("SELECT id FROM lexicon_next.entries WHERE headword='polo'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            wordlists_support::next::set_archived(&pool, retired, true).await;
            let withdrawn = structured_request(&f, "GET", &get_path, Value::Null).await;
            assert_eq!(withdrawn["items"][0]["content_available"], false);
            assert_eq!(withdrawn["items"][0]["answered"], true);
            let after_withdrawal = structured_request(&f, "POST", &run_path, start()).await;
            let qs = structured_request(
                &f,
                "GET",
                &format!(
                    "/api/v1/me/learning-runs/{}/questions",
                    after_withdrawal["id"].as_str().unwrap()
                ),
                Value::Null,
            )
            .await;
            assert_eq!(qs["items"][0]["practice_kind"], Value::Null);
            assert!(qs["items"][0]["multi_select"].is_null());
            assert!(qs["items"][0]["prompt"].is_object());
        }
    }
}

#[sqlx::test]
async fn structured_fallback_uses_only_the_enabled_answer_formats(pool: PgPool) {
    let f = fixture(&pool).await;
    for (policy, expect_spelling, expect_single) in [
        ("strict_tiered_v1", false, false),
        ("mixed_tiered_v1", true, false),
        ("multi_single_v1", false, true),
        ("multi_single_spelling_v1", true, true),
    ] {
        let mut body = preview(&f);
        body["question_type"] = json!("multi_select_en_to_zh");
        body["choice_policy"] = json!(policy);
        let pre = structured_request(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            body.clone(),
        )
        .await;
        if !expect_spelling && !expect_single {
            assert_eq!(pre["can_create"], false);
            assert_eq!(
                pre["choice"]["unavailable_items"][0]["reason"],
                "missing_structure"
            );
            continue;
        }
        assert_eq!(pre["eligible_count"], 1, "{pre}");
        body["name"] = json!("已选题型");
        body["idempotency_key"] = json!(Uuid::now_v7());
        body["preview_fingerprint"] = pre["preview_fingerprint"].clone();
        let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", body).await;
        let types = plan["question_types"].as_array().unwrap();
        assert_eq!(types.contains(&json!("spelling_zh_to_en")), expect_spelling);
        assert_eq!(types.contains(&json!("choice_en_to_zh")), expect_single);
        let run=structured_request(&f,"POST",&format!("/api/v1/me/learning-plans/{}/runs",plan["task"]["id"].as_str().unwrap()),json!({"idempotency_key":Uuid::now_v7(),"expected_revision":plan["task"]["revision"],"after_run_id":null})).await;
        let qs = structured_request(
            &f,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        let q = &qs["items"][0];
        assert!(q["multi_select"].is_null());
        assert_eq!(q["meaning_choice"].is_object(), expect_single, "{q}");
        assert_eq!(q["prompt"].is_object(), !expect_single, "{q}");
    }
}

#[sqlx::test]
async fn new_question_formats_can_share_a_plan_with_follow_along(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let apple_list = f.list;
    let apple = f.entries[0];
    let orange = f.entries[2];
    fixture_list(&mut f, &[apple, orange]).await;
    publish_test_read_aloud_demo(&pool, apple).await;
    enable_test_read_aloud(&mut f);
    let cricket_list = structured_cricket_list(&pool, &f).await;
    let caps = format!("{STRUCTURED_CAPS},mixed-follow-along-v1,practice-readiness-v1");

    for (kind, policy, lists, format) in [
        (
            "multi_select_en_to_zh",
            Some("strict_tiered_v1"),
            json!([apple_list, cricket_list]),
            "multi_select",
        ),
        (
            "form_spelling_zh_to_en",
            None,
            json!([f.list]),
            "form_spelling",
        ),
    ] {
        let mut input = json!({
            "question_type": kind, "choice_policy": policy,
            "follow_along_mode": "mixed_v1", "practice_mode": "mastery_v1",
            "task_type": "longterm", "wordlist_ids": lists,
            "daily_question_count": null, "schedule": null,
        });
        let (status, preview) = call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            input.clone(),
            &caps,
        )
        .await;
        assert_eq!(status, 200, "{preview}");
        assert_eq!(preview["can_create"], true, "{preview}");
        let readiness = preview["practice_readiness"].as_array().unwrap();
        let row = |kind: &str| {
            readiness
                .iter()
                .find(|row| row["question_type"] == kind)
                .unwrap()
        };
        assert_eq!(row("follow_along")["source_count"], 1);
        assert_eq!(row("follow_along")["first_batch_count"], 1);
        if policy.is_some() {
            assert_eq!(row("multi_select")["source_count"], 2);
            assert_eq!(row("multi_select")["first_batch_count"], 1);
            assert_eq!(preview["choice"]["unavailable_count"], 0, "{preview}");
            assert_eq!(preview["choice"]["total_count"], preview["eligible_count"]);
            let mut with_orange = input.clone();
            with_orange["wordlist_ids"][0] = json!(f.list);
            let (status, partial) = call_with_capabilities(
                &f,
                "POST",
                "/api/v1/me/learning-plans/preview",
                with_orange,
                &caps,
            )
            .await;
            assert_eq!(status, 200, "{partial}");
            assert_eq!(partial["choice"]["unavailable_count"], 1, "{partial}");
            assert_eq!(
                partial["choice"]["unavailable_items"][0]["entry_id"],
                json!(orange)
            );
            assert_eq!(partial["eligible_count"], preview["eligible_count"]);
        }
        input["name"] = json!("混合跟读");
        input["idempotency_key"] = json!(Uuid::now_v7());
        input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
        let (status, plan) =
            call_with_capabilities(&f, "POST", "/api/v1/me/learning-plans", input, &caps).await;
        assert_eq!(status, 200, "{plan}");
        assert_eq!(plan["question_types"], json!([kind, "follow_along"]));
        let task_path = format!(
            "/api/v1/me/learning-plans/{}",
            plan["task"]["id"].as_str().unwrap()
        );
        let mixed_only = format!("{ACTIVE_CHOICE_CAPS},mixed-follow-along-v1");
        assert_eq!(
            call_with_capabilities(&f, "GET", &task_path, Value::Null, &mixed_only)
                .await
                .0,
            409
        );
        if policy.is_some() {
            let (status, listing) =
                call_with_capabilities(&f, "GET", "/api/v1/me/learning-plans", Value::Null, &caps)
                    .await;
            assert_eq!(status, 200, "{listing}");
            let listed = listing["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["task"]["id"] == plan["task"]["id"])
                .unwrap();
            assert_eq!(listed["can_start"], true, "{listed}");
            assert_eq!(
                listed["current_cycle"]["total_count"],
                preview["eligible_count"]
            );

            let (status, refreshed) = call_with_capabilities(
                &f,
                "POST",
                &format!("{}/preview", cycle_path(&plan)),
                refresh_request(&plan),
                &caps,
            )
            .await;
            assert_eq!(status, 200, "{refreshed}");
            assert_eq!(
                refreshed["source_refresh"]["unavailable_count"], 0,
                "{refreshed}"
            );
            assert_eq!(
                refreshed["preview"]["eligible_count"],
                preview["eligible_count"]
            );
        }
        let (status, run) = call_with_capabilities(
            &f, "POST", &format!("{task_path}/runs"),
            json!({"idempotency_key":Uuid::now_v7(),"expected_revision":plan["task"]["revision"],"after_run_id":null}),
            &caps,
        ).await;
        assert_eq!(status, 200, "{run}");
        let (status, page) = call_with_capabilities(
            &f,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            ),
            Value::Null,
            &caps,
        )
        .await;
        assert_eq!(status, 200, "{page}");
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{page}");
        assert_eq!(items[0]["follow_along"]["word"], "apple", "{page}");
        assert!(items[0][format].is_null(), "{page}");
        assert!(!items[1][format].is_null(), "{page}");
        assert!(items[1]["follow_along"].is_null(), "{page}");
    }
}
#[sqlx::test]
async fn private_practice_uses_only_batch_options_and_never_seeds_public_recall(pool: PgPool) {
    use wordlists_support::next::{draft_entry_in, enable_practice, publish, scoped_command};
    let mut f = fixture(&pool).await;
    seed_cricket_semantics(&pool).await;
    let actor = wordlists_support::admin(&pool).await;
    enable_practice(&mut f.state, actor, f.auth.subject);
    let options = (*pool.connect_options()).clone().options([
        ("tsz.practice_users", f.auth.subject.to_string()),
        ("tsz.practice_admins", actor.to_string()),
    ]);
    f.state.pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options)
        .await
        .unwrap();
    let batch = Some("private-choices");
    let mut releases = Vec::new();
    for (label, glosses) in [
        ("cricket", vec!["板球", "蟋蟀"]),
        ("polo", vec!["马球衫"]),
        ("squash", vec!["西葫芦植株"]),
        ("apple", vec!["苹果"]),
        ("banana", vec!["香蕉"]),
        ("orange", vec!["橙子"]),
        ("tomato", vec!["番茄"]),
    ] {
        let (_,source,saved)=draft_entry_in(&f.state,label,&glosses,None,|draft|{
            if label!="cricket" {return}
            let grammar=Uuid::now_v7();
            draft["grammar_structures"]=json!([{"id":grammar,"part_of_speech":"noun","sub_pos":draft["senses"][0]["sub_pos"],"variants":[{"id":Uuid::now_v7(),"locale":"en","content":{"version":2,"text":"cricket","annotations":[]}}]}]);
            for sense in draft["senses"].as_array_mut().unwrap(){
                for definition in sense["definitions"].as_array_mut().unwrap(){
                    definition.as_object_mut().unwrap().remove("grammar_unbound");
                    definition["grammar_structure_id"]=json!(grammar);
                }
            }
        }).await;
        let copy=scoped_command(&f.state,actor,"POST","/test-resources/copy-draft",json!({"entry_id":source,"revision":saved["revision"],"lifecycle_revision":1,"sentence_revisions":{}}),batch).await;
        let path = format!("/entries/{}", copy["id"].as_str().unwrap());
        let saved = scoped_command(&f.state, actor, "GET", &path, Value::Null, batch).await;
        let release = publish(&f.state, actor, &path, &saved, batch).await;
        releases.push(release["id"].clone());
    }
    let list = Uuid::now_v7();
    scoped_command(&f.state,actor,"POST","/test-resources/practice",json!({"action":"open","student_id":f.auth.subject,"wordlist_id":list,
        "publication_ids":releases,"expires_at":chrono::Utc::now()+chrono::Duration::hours(1),"name":"仅限本批"}),batch).await;
    for (kind, min_count) in [("multi_select_en_to_zh", 2), ("choice_en_to_zh", 4)] {
        let mut input = json!({"task_type":"longterm","wordlist_ids":[list],"question_type":kind,"choice_policy":"strict_tiered_v1"});
        let preview = structured_request(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            input.clone(),
        )
        .await;
        assert!(
            preview["eligible_count"].as_i64().unwrap() >= min_count,
            "{kind}: {preview}"
        );
        assert_eq!(preview["can_create"], true, "{preview}");
        {
            input["accept_partial_choice"] = json!(true);
            input["name"] = json!(kind);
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
            let rows: Vec<Value> = sqlx::query_scalar(
                "SELECT answer_snapshot FROM learning_questions WHERE run_id=$1",
            )
            .bind(serde_json::from_value::<Uuid>(run["id"].clone()).unwrap())
            .fetch_all(&pool)
            .await
            .unwrap();
            assert!(!rows.is_empty());
            for row in rows {
                let options = if kind == "multi_select_en_to_zh" {
                    &row["multi_select"]["options"]
                } else {
                    &row["choice"]["content"]["options"]
                };
                assert!(
                    options.as_array().is_some_and(|opts| opts.len() >= 4),
                    "{row}"
                );
                for opt in options.as_array().unwrap() {
                    let source = opt.get("candidate").unwrap_or(opt);
                    assert!(
                        releases.contains(&source["source"]["publication_id"]),
                        "{opt}"
                    );
                }
            }
        }
    }
    let leaked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM learning_source.next_choice_candidates c JOIN private_practice.documents d USING(publication_id))").fetch_one(&pool).await.unwrap();
    assert!(!leaked);
    f.state.pool.close().await;
}

#[path = "question_bank_handler/list_meanings.rs"]
mod list_meanings;

#[sqlx::test]
async fn adaptive_wordlist_cross_checks_production_before_meaning_and_scopes_weak_words(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let caps = "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,choice-en-to-zh-v1,adaptive-wordlist-v1";
    let mut input = json!({"task_type":"longterm","wordlist_ids":[f.list],"schedule":null,"daily_question_count":null,
        "practice_mode":"adaptive_v1","question_type":"choice_en_to_zh","choice_policy":"mixed_tiered_v1"});
    let path = "/api/v1/me/learning-plans";
    let (status, p) =
        call_with_capabilities(&f, "POST", &format!("{path}/preview"), input.clone(), caps).await;
    assert_eq!(status, 200, "{p}");
    let mut body = input.clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p["preview_fingerprint"].clone();
    body["name"] = json!("词义确认");
    body["reuse_active"] = json!(true);
    let (status, plan) = call_with_capabilities(&f, "POST", path, body, caps).await;
    assert_eq!(status, 200, "{plan}");
    let (status, run) = call_with_capabilities(
        &f,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
        caps,
    )
    .await;
    assert_eq!(status, 200, "{run}");
    let route = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    assert_eq!(call(&f, "GET", &route, Value::Null).await.0, 409);
    for round in 1..=3 {
        let (status, page) =
            call_with_capabilities(&f, "GET", &format!("{route}/questions"), Value::Null, caps)
                .await;
        assert_eq!(status, 200, "{page}");
        let q = &page["items"][round - 1];
        let answer = if round == 2 {
            let options = q["meaning_choice"]["options"].as_array().unwrap();
            options.iter().find(|o| o["definition"] == "苹果").unwrap()["option_id"]
                .as_str()
                .unwrap()
        } else {
            assert!(q["prompt"].is_object(), "{q}");
            "wrong"
        };
        let (status, receipt) = call_with_capabilities(
            &f,
            "POST",
            &format!("{route}/answers"),
            learning_tasks_support::answer_body(q, answer),
            caps,
        )
        .await;
        assert_eq!(status, 200, "{receipt}");
        if round == 3 {
            assert_eq!(receipt["run"]["state"], "completed");
            assert_eq!(receipt["run"]["adaptive"]["partial"], 1);
        }
    }
    let (_, last) =
        call_with_capabilities(&f, "POST", &format!("{path}/preview"), input.clone(), caps).await;
    assert_eq!(last["previous_practice"]["run_id"], run["id"]);
    assert_eq!(last["previous_practice"]["weak_count"], 1);
    input["weak_from_run_id"] = run["id"].clone();
    let (status, weak) =
        call_with_capabilities(&f, "POST", &format!("{path}/preview"), input.clone(), caps).await;
    assert_eq!(status, 200, "{weak}");
    assert_eq!(weak["eligible_count"], 1);
    input["weak_from_run_id"] = json!(Uuid::now_v7());
    assert_eq!(
        call_with_capabilities(&f, "POST", &format!("{path}/preview"), input, caps)
            .await
            .0,
        404
    );
}

const ADAPTIVE_CHOICE_CAPS: &str = "choice-v1,mastery-v1,wordlist-spelling-v1,strict-choice-v1,practice-config-v1,choice-en-to-zh-v1,adaptive-wordlist-v1";
async fn adaptive_choice_fixture(pool: &PgPool, spares: usize) -> Fixture {
    let f = fixture(pool).await;
    for (word, zh, gloss) in [
        ("peach", "桃子", "a fuzzy fruit"),
        ("plum", "李子", "a purple fruit"),
    ]
    .into_iter()
    .take(spares)
    {
        wordlists_support::next::published_entry(pool, word, &[zh]).await;
        let sense = json!([{"id":format!("{word}-fruit"),"glosses":[gloss],"hypernyms":[{"word":"fruit"}],"translations":[{"code":"zh","word":zh}]}]);
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) SELECT id,$1,$1,'noun',$2,'owned-fixture' FROM dictionary.datasets WHERE status='active'").bind(word).bind(sense).execute(pool).await.unwrap();
    }

    f
}

async fn open_adaptive_choice(f: &Fixture, policy: &str) -> Value {
    let caps = ADAPTIVE_CHOICE_CAPS;
    let mut body = json!({"task_type":"longterm","wordlist_ids":[f.list],"schedule":null,"daily_question_count":null,
        "practice_mode":"adaptive_v1","question_type":"choice_en_to_zh","choice_policy":policy});
    let path = "/api/v1/me/learning-plans";
    let (status, p) =
        call_with_capabilities(f, "POST", &format!("{path}/preview"), body.clone(), caps).await;
    assert_eq!(status, 200, "{p}");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p["preview_fingerprint"].clone();
    body["name"] = json!("单选确认");
    body["reuse_active"] = json!(true);
    let (status, plan) = call_with_capabilities(f, "POST", path, body, caps).await;
    assert_eq!(status, 200, "{plan}");
    let (status, run) = call_with_capabilities(
        f,
        "POST",
        &format!("{path}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
        caps,
    )
    .await;
    assert_eq!(status, 200, "{run}");

    run
}

#[sqlx::test]
async fn adaptive_wordlist_uses_distinct_safe_distractors_for_recognition(pool: PgPool) {
    let f = adaptive_choice_fixture(&pool, 2).await;
    let caps = ADAPTIVE_CHOICE_CAPS;
    let run = open_adaptive_choice(&f, "strict_tiered_v1").await;
    let route = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let mut sets = std::collections::HashSet::new();
    for round in 1..=3 {
        let (_, page) =
            call_with_capabilities(&f, "GET", &format!("{route}/questions"), Value::Null, caps)
                .await;
        let q = &page["items"][round - 1];
        let options = q["meaning_choice"]["options"].as_array().unwrap();
        let mut definitions: Vec<_> = options
            .iter()
            .map(|o| o["definition"].as_str().unwrap().to_owned())
            .collect();
        definitions.sort();
        assert!(sets.insert(definitions), "repeated set in round {round}");
        let answer = options.iter().find(|o| o["definition"] == "苹果").unwrap()["option_id"]
            .as_str()
            .unwrap();
        let (status, receipt) = call_with_capabilities(
            &f,
            "POST",
            &format!("{route}/answers"),
            learning_tasks_support::answer_body(q, answer),
            caps,
        )
        .await;
        assert_eq!(status, 200, "{receipt}");
        if round < 3 {
            assert!(receipt["question"]["feedback"].is_null());
            assert_eq!(receipt["question"]["feedback_pending"], true);
        }
        if round == 3 {
            assert_eq!(receipt["run"]["adaptive"]["independent"], 1);
        }
    }
}

#[sqlx::test]
async fn adaptive_wordlist_multiselect_keeps_one_word_and_caps_repeated_material(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let caps = format!("{STRUCTURED_CAPS},adaptive-wordlist-v1");
    let plans = "/api/v1/me/learning-plans";
    let mut body = json!({"task_type":"longterm","wordlist_ids":[list],"schedule":null,"daily_question_count":null,
        "practice_mode":"adaptive_v1","question_type":"multi_select_en_to_zh","choice_policy":"strict_tiered_v1"});
    let (status, p) =
        call_with_capabilities(&f, "POST", &format!("{plans}/preview"), body.clone(), &caps).await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["eligible_count"], 1, "{p}");
    body["idempotency_key"] = json!(Uuid::now_v7());
    body["preview_fingerprint"] = p["preview_fingerprint"].clone();
    body["name"] = json!("多选确认");
    body["reuse_active"] = json!(true);
    let (status, plan) = call_with_capabilities(&f, "POST", plans, body, &caps).await;
    assert_eq!(status, 200, "{plan}");
    let (status, run) = call_with_capabilities(
        &f,
        "POST",
        &format!("{plans}/{}/runs", plan["task"]["id"].as_str().unwrap()),
        learning_tasks_support::start_body(None),
        &caps,
    )
    .await;
    assert_eq!(status, 200, "{run}");
    let route = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    for i in 0..3 {
        let (_, page) =
            call_with_capabilities(&f, "GET", &format!("{route}/questions"), Value::Null, &caps)
                .await;
        let q = &page["items"][i];
        assert!(q["multi_select"].is_object(), "{q}");
        let (status, a) = call_with_capabilities(
            &f,
            "POST",
            &format!("{route}/answers"),
            learning_tasks_support::answer_body(q, "不确定"),
            &caps,
        )
        .await;
        assert_eq!(status, 200, "{a}");
        if i == 2 {
            assert_eq!(a["run"]["state"], "completed");
            assert_eq!(a["run"]["adaptive"]["independent"], 0);
        }
    }
}

async fn retire_adaptive_distractor(pool: &PgPool, run: &Value) {
    let entry: Uuid = sqlx::query_scalar(
        "SELECT (opt#>>'{candidate,source,entry_id}')::uuid
           FROM learning_cycle_units u JOIN learning_runs r ON r.cycle_id=u.cycle_id
           CROSS JOIN LATERAL jsonb_array_elements(u.adaptive->'materials') material
           CROSS JOIN LATERAL jsonb_array_elements(material#>'{answer,choice,content,options}') opt
           WHERE r.id=$1 AND (opt#>>'{candidate,source,entry_id}')::uuid<>u.entry_id LIMIT 1",
    )
    .bind(serde_json::from_value::<Uuid>(run["id"].clone()).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE lexicon_next.entries SET status='archived',lifecycle_revision=lifecycle_revision+1 WHERE id=$1").bind(entry).execute(pool).await.unwrap();
}

#[sqlx::test]
async fn adaptive_wordlist_restarts_after_issued_distractor_is_retired(pool: PgPool) {
    let f = adaptive_choice_fixture(&pool, 2).await;
    let run = open_adaptive_choice(&f, "strict_tiered_v1").await;
    retire_adaptive_distractor(&pool, &run).await;
    let path = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let (status, old) =
        call_with_capabilities(&f, "GET", &path, Value::Null, ADAPTIVE_CHOICE_CAPS).await;
    assert_eq!(status, 200, "{old}");
    assert_eq!(old["state"], "invalidated");
    let next = open_adaptive_choice(&f, "strict_tiered_v1").await;
    assert_ne!(next["id"], run["id"]);
    assert_eq!(next["state"], "active");
}

#[sqlx::test]
async fn adaptive_wordlist_replaces_a_retired_distractor_before_it_is_asked(pool: PgPool) {
    let f = adaptive_choice_fixture(&pool, 1).await;
    let run = open_adaptive_choice(&f, "mixed_tiered_v1").await;
    retire_adaptive_distractor(&pool, &run).await;
    let route = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let (_, page) = call_with_capabilities(
        &f,
        "GET",
        &format!("{route}/questions"),
        Value::Null,
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    let q = &page["items"][0];
    assert!(q["prompt"].is_object());
    let (status, answer) = call_with_capabilities(
        &f,
        "POST",
        &format!("{route}/answers"),
        learning_tasks_support::answer_body(q, "apple"),
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["run"]["adaptive"]["round"], 2);
    let (_, page) = call_with_capabilities(
        &f,
        "GET",
        &format!("{route}/questions"),
        Value::Null,
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    let second = &page["items"][1];
    assert!(second["meaning_choice"].is_object());
    let (status, receipt) = call_with_capabilities(
        &f,
        "POST",
        &format!("{route}/answers"),
        learning_tasks_support::answer_body(second, "不确定"),
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["run"]["state"], "active");
    let (_, page) = call_with_capabilities(
        &f,
        "GET",
        &format!("{route}/questions"),
        Value::Null,
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    let last = &page["items"][2];
    let answer = last["meaning_choice"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["definition"] == "苹果")
        .unwrap()["option_id"]
        .as_str()
        .unwrap();
    let (status, done) = call_with_capabilities(
        &f,
        "POST",
        &format!("{route}/answers"),
        learning_tasks_support::answer_body(last, answer),
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["run"]["state"], "completed");
    assert_eq!(done["run"]["adaptive"]["insufficient"], 1);
}

#[sqlx::test]
async fn adaptive_wordlist_keeps_last_answer_when_no_safe_next_question_exists(pool: PgPool) {
    let f = fixture(&pool).await;
    let run = open_adaptive_choice(&f, "mixed_tiered_v1").await;
    retire_adaptive_distractor(&pool, &run).await;
    let route = format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap());
    let (_, page) = call_with_capabilities(
        &f,
        "GET",
        &format!("{route}/questions"),
        Value::Null,
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    let answer = learning_tasks_support::answer_body(&page["items"][0], "apple");
    let (status, receipt) = call_with_capabilities(
        &f,
        "POST",
        &format!("{route}/answers"),
        answer.clone(),
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["run"]["state"], "invalidated");
    assert_eq!(receipt["run"]["answered_count"], 1);
    assert!(receipt["run"]["completion_id"].is_null());
    let (_, replay) = call_with_capabilities(
        &f,
        "POST",
        &format!("{route}/answers"),
        answer,
        ADAPTIVE_CHOICE_CAPS,
    )
    .await;
    assert_eq!(receipt["answer_id"], replay["answer_id"]);
    let next = open_adaptive_choice(&f, "mixed_tiered_v1").await;
    assert_ne!(next["id"], run["id"]);
    assert_eq!(next["state"], "active");
}

#[sqlx::test]
async fn check_in_tracks_mastery_retries_once_under_answer_replay(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    let p = mastery_plan(&f, "daily", true, 20).await;
    let calendar = "/api/v1/me/check-ins";
    let (code, before) = call(&f, "GET", calendar, Value::Null).await;
    assert_eq!(code, 200, "{before}");
    assert_eq!(before["days"][0]["total"], 4, "{before}");
    let run = open(&f, &p).await;
    let qs = questions(&f, &run).await;
    let path = format!(
        "/api/v1/me/learning-runs/{}/answers",
        run["id"].as_str().unwrap()
    );
    let input = json!({"idempotency_key":Uuid::now_v7(),"question_id":qs["items"][0]["id"],"answer":"不确定"});
    let (a, b) = tokio::join!(
        call(&f, "POST", &path, input.clone()),
        call(&f, "POST", &path, input)
    );
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(b.0, 200, "{}", b.1);
    assert_eq!(a.1["answer_id"], b.1["answer_id"]);
    let (_, after) = call(&f, "GET", calendar, Value::Null).await;
    assert_eq!(after["days"][0]["total"], 5, "{after}");
    assert_eq!(after["days"][0]["answered"], 1);
}

#[sqlx::test]
async fn check_in_retains_answers_when_mastery_sources_are_refreshed(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let ids = f.entries.clone();
    fixture_list(&mut f, &ids).await;
    let plan = mastery_plan(&f, "daily", true, 4).await;
    let run = open(&f, &plan).await;
    let qs = questions(&f, &run).await;
    let q = &qs["items"][0];
    let correct:String=sqlx::query_scalar("SELECT answer_snapshot->'choice'->>'correct_option_id' FROM learning_questions WHERE id=$1")
        .bind(Uuid::parse_str(q["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
    let answer = call(
        &f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        learning_tasks_support::answer_body(q, &correct),
    )
    .await;
    assert_eq!(answer.0, 200, "{}", answer.1);
    let preview = preview_source_refresh(&f, &plan).await;
    let response = call(
        &f,
        "POST",
        &cycle_path(&plan),
        refresh_confirmation(&plan, &preview, Uuid::now_v7()),
    )
    .await;
    assert_eq!(response.0, 200, "{}", response.1);
    for reopen in [false, true] {
        if reopen {
            let path = format!(
                "/api/v1/me/learning-plans/{}/runs",
                plan["task"]["id"].as_str().unwrap()
            );
            let r=call(&f,"POST",&path,json!({"idempotency_key":Uuid::now_v7(),"expected_revision":plan["task"]["revision"],"after_run_id":run["id"]})).await;
            assert_eq!(r.0, 200, "{}", r.1);
        }
        let (_, m) = call(&f, "GET", "/api/v1/me/check-ins", Value::Null).await;
        assert_eq!(m["days"][0]["answered"], 1, "{m}");
        assert_eq!(m["days"][0]["total"], 4, "{m}");
    }
}

#[sqlx::test]
async fn check_in_custom_item_identity_includes_list(pool: PgPool) {
    let f = fixture(&pool).await;
    let other = Uuid::now_v7();
    sqlx::query("INSERT INTO wordlists(id,name,owner_user_id,create_key,create_hash) VALUES ($1,'另一组',$2,$1,'hash')")
        .bind(other).bind(f.auth.subject).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1")
        .bind(f.list)
        .execute(&pool)
        .await
        .unwrap();
    let item = Uuid::now_v7();
    for (list, word, meaning) in [(f.list, "bright", "明亮"), (other, "quiet", "安静")] {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,position,custom_word) VALUES ($1,$2,0,$3)")
            .bind(list).bind(item).bind(json!({"word":word,"definition":meaning})).execute(&pool).await.unwrap();
    }
    let mut input = json!({"wordlist_ids":[f.list,other],"practice_mode":"mastery_v1","task_type":"daily","question_type":"spelling_zh_to_en","daily_question_count":2,"schedule":null});
    let (code, p) = call(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    assert_eq!(code, 200, "{p}");
    input["name"] = json!("自定义词");
    input["preview_fingerprint"] = p["preview_fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    let (code, p) = call(&f, "POST", "/api/v1/me/learning-plans", input).await;
    assert_eq!(code, 200, "{p}");
    let (_, m) = call(&f, "GET", "/api/v1/me/check-ins", Value::Null).await;
    assert_eq!(open(&f, &p).await["target_count"], 2);
    assert_eq!(m["days"][0]["total"], 2, "{m}");
}

#[sqlx::test]
async fn study_board_offers_next_structured_batch(pool: PgPool) {
    let f = fixture(&pool).await;
    let list = structured_cricket_list(&pool, &f).await;
    let mut input = json!({"task_type":"longterm","wordlist_ids":[list],"question_type":"multi_select_en_to_zh","choice_policy":"strict_tiered_v1"});
    let preview = structured_request(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input.clone(),
    )
    .await;
    input["name"] = json!("长期分批");
    input["idempotency_key"] = json!(Uuid::now_v7());
    input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", input).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let first =
        structured_request(&f, "POST", &path, learning_tasks_support::start_body(None)).await;
    let questions_path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        first["id"].as_str().unwrap()
    );
    let questions = structured_request(&f, "GET", &questions_path, Value::Null).await;
    let question = &questions["items"][0];
    let choices: Vec<_> = question["multi_select"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| matches!(o["definition"].as_str(), Some("板球" | "蟋蟀")))
        .map(|o| o["option_id"].clone())
        .collect();
    assert_eq!(choices.len(), 2);
    let answer = structured_request(
        &f, "POST", &learning_tasks_support::answer_path(&first),
        json!({"idempotency_key":Uuid::now_v7(),"question_id":question["id"],"selected_option_ids":choices}),
    ).await;
    assert_eq!(answer["is_correct"], true, "{answer}");

    let board = structured_request(&f, "GET", "/api/v1/me/study-overview", Value::Null).await;
    assert_eq!(board["featured"]["action"], "start", "{board}");
    assert_eq!(board["featured"]["run_id"], first["id"]);
    let second = structured_request(
        &f,
        "POST",
        &path,
        learning_tasks_support::start_body(first["id"].as_str()),
    )
    .await;
    assert_ne!(first["id"], second["id"]);
}
#[path = "question_bank_handler/skills.rs"]
mod skills;

#[sqlx::test]
#[ignore = "run alone: SQLx query event counting requires an isolated tracing subscriber"]
async fn platform_preview_batches_target_evidence_within_one_page(pool: PgPool) {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tracing_subscriber::prelude::*;
    struct Counter(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Counter {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "sqlx::query" {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let mut f = fixture(&pool).await;
    seed_corpus(&pool, f.entries[0], 64, 10000, 20000, "other", "备用").await;
    let ids = seed_corpus(&pool, f.entries[0], 40, 30000, 40000, "target", "目标").await;
    let count = Arc::new(AtomicUsize::new(0));
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Counter(count.clone())),
    );
    let mut totals = Vec::new();
    for size in [1, 40] {
        fixture_list(&mut f, &ids[..size]).await;
        count.store(0, Ordering::Relaxed);
        let (status, result) =
            call(&f, "POST", "/api/v1/me/learning-plans/preview", preview(&f)).await;
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["eligible_count"], size);
        totals.push(count.load(Ordering::Relaxed));
    }
    eprintln!("SQL events for 1 and 40 targets: {totals:?}");
    assert!(
        totals[0] > 0 && totals[1] > 0 && totals[1] < 200 && totals[1] <= totals[0] + 20,
        "same candidate page should not require per-target lookups: {totals:?}"
    );
}

#[sqlx::test]
async fn batched_bank_preview_never_borrows_a_missing_projection(pool: PgPool) {
    let mut f = fixture(&pool).await;
    seed_corpus(&pool, f.entries[0], 6, 10000, 20000, "other", "备用").await;
    let ids = seed_corpus(&pool, f.entries[0], 2, 30000, 40000, "target", "目标").await;
    fixture_list(&mut f, &ids).await;
    let mut body = preview(&f);
    body["choice_policy"] = json!("strict_tiered_v1");
    let path = "/api/v1/me/learning-plans/preview";
    let (status, before) = strict_call(&f, "POST", path, body.clone()).await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(before["eligible_count"], 2);
    // Leave the dictionary entry in place: only structured choices may
    // reconstruct its evidence from the unindexed source.
    let deleted =
        sqlx::query("DELETE FROM dictionary.choice_semantics WHERE normalized_term='aaunit0000'")
            .execute(&pool)
            .await
            .unwrap();
    assert_eq!(deleted.rows_affected(), 1);
    let (status, after) = strict_call(&f, "POST", path, body).await;
    assert_eq!(status, 200, "{after}");
    assert_eq!(after["eligible_count"], 1, "{after}");
    let missing = &after["choice"]["unavailable_items"][0];
    assert_eq!(missing["entry_id"], json!(ids[0]));
    assert_eq!(missing["reason"], "evidence_incomplete");
}

#[sqlx::test]
async fn choice_preview_does_not_block_spelling_start(pool: PgPool) {
    let f = fixture(&pool).await;
    let plan = longterm_spelling_plan(&f).await;
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plan["task"]["id"].as_str().unwrap()
    );
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_choice_candidates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let input = json!({"question_type":"choice_en_to_zh","choice_policy":"strict_tiered_v1","practice_mode":"mastery_v1","task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
    let preview = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        input,
        DIRECT_CHOICE_CAPS,
    );
    let concurrent = async {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks WHERE relation='learning_source.next_choice_candidates'::regclass AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))").fetch_one(&mut *gate).await.unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("preview must reach candidate search");
        let mut editor = pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM wordlists WHERE id=$1 FOR UPDATE NOWAIT")
            .bind(f.list)
            .execute(&mut *editor)
            .await
            .expect("preview blocked list edits");
        sqlx::query("SELECT id FROM lexicon_next.entries WHERE id=$1 FOR UPDATE NOWAIT")
            .bind(f.entries[0])
            .execute(&mut *editor)
            .await
            .expect("preview blocked withdrawal");
        editor.rollback().await.unwrap();
        let start = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            call_with_capabilities(
                &f,
                "POST",
                &path,
                learning_tasks_support::start_body(None),
                DIRECT_CHOICE_CAPS,
            ),
        )
        .await;
        gate.rollback().await.unwrap();
        start
    };
    let (preview, start) = tokio::join!(preview, concurrent);
    assert_eq!(preview.0, 200, "{}", preview.1);
    let (status, run) = start.expect("opening a run waited for candidate search");
    assert_eq!(status, 200, "{run}");
}

#[sqlx::test]
async fn ordinary_choice_creation_reuses_confirmed_preview(pool: PgPool) {
    let f = fixture(&pool).await;
    let mut input = prepare_direct_choice(&f).await;
    input["reuse_active"] = json!(false);
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_choice_candidates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let created = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans",
            input,
            DIRECT_CHOICE_CAPS,
        ),
    )
    .await;
    gate.rollback().await.unwrap();
    let (status, plan) = created.expect("ordinary create searched the index again");
    assert_eq!(status, 200, "{plan}");
}

#[sqlx::test]
async fn fresh_choice_summary_rechecks_membership_and_is_invalidated_on_open(pool: PgPool) {
    let f = fixture(&pool).await;
    let mut input = prepare_direct_choice(&f).await;
    input["reuse_active"] = json!(false);
    let mut plans = vec![];
    for _ in 0..2 {
        input["idempotency_key"] = json!(Uuid::now_v7());
        let (status, plan) = call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans",
            input.clone(),
            DIRECT_CHOICE_CAPS,
        )
        .await;
        assert_eq!(status, 200, "{plan}");
        plans.push(plan);
    }
    let read = || {
        call_with_capabilities(
            &f,
            "GET",
            "/api/v1/me/study-tasks",
            Value::Null,
            DIRECT_CHOICE_CAPS,
        )
    };
    let (status, page) = read().await;
    assert_eq!(status, 200, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["action"] == "start"));
    let signatures = || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT count(*),count(distinct signature) FROM learning_initial_choice_batches",
        )
        .fetch_one(&pool)
    };
    assert_eq!(signatures().await.unwrap(), (2, 1));
    let path = format!(
        "/api/v1/me/learning-plans/{}/runs",
        plans[0]["task"]["id"].as_str().unwrap()
    );
    let (status, run) = call_with_capabilities(
        &f,
        "POST",
        &path,
        learning_tasks_support::start_body(None),
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(signatures().await.unwrap(), (1, 1));
    let (status, updated) = read().await;
    assert_eq!(status, 200);
    assert!(
        updated["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["run_id"] == run["id"])
    );
    wordlists_support::next::set_archived(&pool, f.entries[0], true).await;
    let (status, blocked) = read().await;
    assert_eq!(status, 200);
    assert!(
        blocked["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["action"] != "start"),
        "{blocked}"
    );
}

#[sqlx::test]
async fn daily_choice_preview_reuses_only_same_direction_and_current_evidence(pool: PgPool) {
    let f = fixture(&pool).await;
    let long = prepare_direct_choice(&f).await;
    let mut input = preview(&f);
    input["practice_mode"] = json!("mastery_v1");
    input["choice_policy"] = json!("strict_tiered_v1");
    input["question_type"] = json!("choice_en_to_zh");
    let read = |body| {
        call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            body,
            DIRECT_CHOICE_CAPS,
        )
    };
    // Different plan configuration, same public target. No new evidence search.
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE dictionary.entry_contents IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), read(input.clone())).await;
    gate.rollback().await.unwrap();
    let (status, daily) = result.expect("daily preview searched for the same draw again");
    assert_eq!(status, 200, "{daily}");
    assert_eq!(daily["eligible_count"], 1);
    assert_ne!(daily["preview_fingerprint"], long["preview_fingerprint"]);
    input["question_type"] = json!("choice_zh_to_en");
    let (status, reverse) = read(input.clone()).await;
    assert_eq!(status, 200, "{reverse}");
    assert_eq!(reverse["eligible_count"], 1);
    wordlists_support::next::set_archived(&pool, f.entries[1], true).await;
    let (status, changed) = read(input).await;
    assert_eq!(status, 200, "{changed}");
    assert_eq!(changed["eligible_count"], 0);
    assert_eq!(changed["can_create"], false);
}

#[sqlx::test]
async fn concurrent_public_previews_preserve_private_memberships(pool: PgPool) {
    let f = fixture(&pool).await;
    let (_, auth) = account_deletion_support::setup_bound(&pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(auth.subject)
    .execute(&pool)
    .await
    .unwrap();
    let mut second = Fixture {
        state: f.state.clone(),
        auth,
        list: Uuid::nil(),
        entries: f.entries.clone(),
    };
    fixture_list(&mut second, &f.entries[..1]).await;
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_choice_candidates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let release = async {
        tokio::time::timeout(std::time::Duration::from_secs(4),async{
            while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks WHERE relation='learning_source.next_choice_candidates'::regclass AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))").fetch_one(&mut *gate).await.unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let waiting:i64=sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE relation='learning_source.next_choice_candidates'::regclass AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database())").fetch_one(&mut *gate).await.unwrap();
        gate.rollback().await.unwrap();
        waiting
    };
    let (a, b, waiting) = tokio::join!(
        prepare_direct_choice(&f),
        prepare_direct_choice(&second),
        release
    );
    assert_eq!(waiting, 1);
    assert_ne!(a["preview_fingerprint"], b["preview_fingerprint"]);
    for (learner, input) in [(&f, a), (&second, b)] {
        let (status, plan) = call_with_capabilities(
            learner,
            "POST",
            "/api/v1/me/learning-plans",
            input,
            DIRECT_CHOICE_CAPS,
        )
        .await;
        assert_eq!(status, 200, "{plan}");
        let id: Uuid = serde_json::from_value(plan["current_cycle"]["id"].clone()).unwrap();
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM learning_cycle_units u JOIN wordlist_items i ON i.wordlist_id=u.source_wordlist_id AND i.learning_membership_id=u.source_membership_id WHERE u.cycle_id=$1 AND i.wordlist_id=$2")
            .bind(id).bind(learner.list).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 1);
    }
}

#[sqlx::test]
async fn pre_a1_excludes_higher_sense_even_with_easy_gloss(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("UPDATE student_profiles SET cefr_level='Pre-A1' WHERE user_id=$1")
        .bind(f.auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE pre_a1_controls SET editing=true,publishing=true")
        .execute(&pool)
        .await
        .unwrap();
    // Four choices would be possible only by borrowing the fourth, A1, sense.
    for (i, id) in f.entries.iter().enumerate() {
        wordlists_support::next::republish(&pool, *id, |draft| {
            if i < 3 {
                draft["senses"][0]["level"] = json!("Pre-A1");
            }
            draft["senses"][0]["definitions"][0]["level"] = json!("Pre-A1");
        })
        .await;
    }
    let mut request = preview(&f);
    request["choice_policy"] = json!("strict_tiered_v1");
    request["practice_mode"] = json!("mastery_v1");
    for _ in 0..2 {
        let (status, body) = call_with_capabilities(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            request.clone(),
            DIRECT_CHOICE_CAPS,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["can_create"], false, "{body}");
        assert_eq!(body["eligible_count"], 0, "{body}");
    }
    wordlists_support::next::republish(&pool, f.entries[3], |draft| {
        draft["senses"][0]["level"] = json!("Pre-A1");
    })
    .await;
    let (status, body) = call_with_capabilities(
        &f,
        "POST",
        "/api/v1/me/learning-plans/preview",
        request,
        DIRECT_CHOICE_CAPS,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["can_create"], true, "{body}");
}
