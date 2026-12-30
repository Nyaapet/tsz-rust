use super::*;

#[path = "publication_sentence_requirements.rs"]
mod sentence_requirements;

#[path = "definition_associations.rs"]
mod definition_associations;

pub(super) async fn fixture(state: &AppState, pool: &PgPool, actor: Uuid) -> (String, Value) {
    let entry = create(state, actor).await;
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());
    let mut content = draft();
    content["form_editor"] = form_editor();
    let group = Uuid::now_v7();
    content["sense_groups"] = json!([{"id":group,"name_zh":"位置","name_en":"position"}]);
    content["grammar_structures"] = json!([]);
    let sub: String = sqlx::query_scalar("SELECT s.code FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id WHERE p.code='noun' ORDER BY s.code LIMIT 1").fetch_one(pool).await.unwrap();
    for sense in content["senses"].as_array_mut().unwrap() {
        sense["level"] = json!("A1");
        sense["sub_pos"] = json!(sub);
        sense["sense_group_id"] = json!(group);
        for definition in sense["definitions"].as_array_mut().unwrap() {
            definition["level"] = json!("A1");
            definition["grammar_unbound"] = json!(true);
        }
    }
    // Raw complete wire uses all authoring capabilities, as does Admin.
    let (status, saved) = full_call(
        state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":1,"draft":content}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    (path, saved)
}
pub(super) async fn full_call(
    state: &AppState,
    actor: Uuid,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let pairs = !path.ends_with("?legacy");
    let uri = if path.starts_with("/api/v1/") {
        path.to_owned()
    } else {
        format!("{ROOT}{path}")
    };
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    for header in [
        "forms",
        "medium-ownership",
        "sense-groups",
        "grammar",
        "sense-metadata",
        "definitions",
        "sentences",
        "sentence-details",
        "sentence-associations",
        "published-sentence-texts",
        "sentence-drafts",
        "equivalents",
        "relations",
        "publications",
        "levels",
    ] {
        req = req.header(format!("x-tsz-next-{header}"), "v1");
    }
    if path.ends_with("?multi-grammar") {
        req = req.header("x-tsz-next-grammar-multi-sub-pos", "v1");
    }
    if path.ends_with("?definition-associations") {
        req = req.header("x-tsz-next-definition-associations", "v1");
    }
    if !path.ends_with("?legacy-subtitles") {
        req = req.header("x-tsz-next-sense-group-subtitles", "v1");
    }
    if !path.ends_with("?legacy-spelling") {
        req = req.header("X-TSZ-Reading-Spelling-Speech", "v1");
    }
    if !path.ends_with("?legacy-links") {
        req = req.header("x-tsz-next-grammar-form-links", "v1");
    }
    if !path.ends_with("?legacy-questions") {
        req = req.header("x-tsz-next-form-questions", "v1");
    }
    if path.ends_with("?dedicated-forms") {
        req = req.header("x-tsz-next-dedicated-forms", "v1");
    }
    if pairs {
        req = req.header("x-tsz-next-dialect-pairs", "v1");
    }
    req = req.header(
        "authorization",
        format!(
            "Bearer {}",
            state.admin_token_manager.generate(actor, "admin").unwrap()
        ),
    );
    let response = tsz_rust::router(state.clone())
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    (status, value)
}
async fn checked(
    state: &AppState,
    actor: Uuid,
    path: &str,
    revision: i64,
    lifecycle: i64,
) -> Value {
    let (status, preview) = full_call(
        state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        json!({"base_revision":revision,"base_lifecycle_revision":lifecycle}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    preview
}
fn command(preview: &Value) -> Value {
    json!({"request_id":Uuid::now_v7(),"base_revision":preview["revision"],"base_lifecycle_revision":preview["lifecycle_revision"],"preview_token":preview["preview_token"]})
}
const PUBLISH: &[&str] = &[
    "words.access",
    "words.create",
    "words.edit",
    "words.publish",
    "words.archive",
    "words.restore",
];

#[sqlx::test]
async fn correct_unused_numeral_catalog_and_republish_existing_word(pool: PgPool) {
    let part = Uuid::now_v7();
    let sub = Uuid::now_v7();
    sqlx::query("INSERT INTO catalog.parts_of_speech(id,kind,code,name_zh,name_en,short_name_zh,abbreviation,full_name_en) VALUES($1,'word','numural','数词','Numeral','数词','num.','Numeral')")
        .bind(part).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO catalog.sub_parts_of_speech(id,part_of_speech_id,code,name_zh,name_en,short_name_zh,abbreviation,full_name_en) VALUES($1,$2,'NUM','基数词','Cardinal numeral','基数词','num.','Cardinal numeral')")
        .bind(sub).bind(part).execute(&pool).await.unwrap();
    let version: i64 = sqlx::query_scalar("SELECT version FROM catalog.metadata WHERE id=TRUE")
        .fetch_one(&pool)
        .await
        .unwrap();
    let up = include_str!("../../migrations/20261221110000_numeral_catalog_code.up.sql");
    for _ in 0..2 {
        sqlx::raw_sql(up).execute(&pool).await.unwrap();
    }
    let repaired: (String, Uuid, String) = sqlx::query_as("SELECT p.code,s.id,s.code FROM catalog.parts_of_speech p JOIN catalog.sub_parts_of_speech s ON s.part_of_speech_id=p.id WHERE p.id=$1")
        .bind(part).fetch_one(&pool).await.unwrap();
    assert_eq!(repaired, ("numeral".into(), sub, "NUM".into()));
    let current_version: i64 =
        sqlx::query_scalar("SELECT version FROM catalog.metadata WHERE id=TRUE")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(current_version, version + 1);

    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (status, entry) = full_call(
        &state,
        actor,
        "POST",
        "/entries",
        json!({"target_language":"en","kind":"word","headword":"three"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{entry}");
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());
    let group = Uuid::now_v7();
    let noun_sub: String = sqlx::query_scalar("SELECT s.code FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id WHERE p.code='noun' ORDER BY s.code LIMIT 1").fetch_one(&pool).await.unwrap();
    let mut editor = wordlists_support::next::form_editor("three", "three");
    editor["contents"][0]["dialect_rules"]["spelling_mode"] = json!("unified");
    for dialect in ["uk", "us"] {
        editor["contents"][0]["regional_variants"][dialect]["pronunciations"][0]["dict_phonetic"] =
            json!("θriː");
        editor["contents"][0]["regional_variants"][dialect]["pronunciations"][0]["actual_pron"] =
            json!("θriː");
    }
    let mut draft = json!({"schema_version":1,"headword":"three","forms":[],"form_editor":editor,
        "sense_groups":[{"id":group,"name_zh":"数字三","name_en":"Number three"}],
        "grammar_structures":[],
        "senses":[{"id":Uuid::now_v7(),"part_of_speech":"noun","sub_pos":noun_sub,"level":"A1","sense_group_id":group,
            "definitions":[{"id":Uuid::now_v7(),"locale":"en","style":"definition","text":"The number 3","level":"A1","grammar_unbound":true},{"id":Uuid::now_v7(),"locale":"zh-Hans","style":"definition","text":"数字三","level":"A1","grammar_unbound":true}],
            "equivalents":[{"id":Uuid::now_v7(),"locale":"zh-Hans","text":"三"}]}]});
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":1,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let preview = checked(&state, actor, &path, 2, 1).await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    let (status, before) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{before}");

    draft = saved["draft"].clone();
    draft["form_editor"]["pos"][0]["pos"] = json!("numeral");
    draft["senses"][0]["part_of_speech"] = json!("numeral");
    draft["senses"][0]["sub_pos"] = json!("NUM");
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let preview = checked(&state, actor, &path, 3, 2).await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    let (status, after) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_ne!(before["id"], after["id"]);
    assert_eq!(
        after["snapshot"]["draft"]["senses"][0]["part_of_speech"],
        "numeral"
    );
    assert_eq!(after["snapshot"]["draft"]["senses"][0]["sub_pos"], "NUM");

    let entry_id: Uuid = serde_json::from_value(entry["id"].clone()).unwrap();
    let old_id: Uuid = serde_json::from_value(before["id"].clone()).unwrap();
    let historical: Value =
        sqlx::query_scalar("SELECT snapshot FROM lexicon_next.publications WHERE id=$1")
            .bind(old_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(historical["draft"]["senses"][0]["part_of_speech"], "noun");
    let projected: Value = sqlx::query_scalar(
        "SELECT snapshot FROM lexicon_next.dictionary_publications WHERE entry_id=$1",
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(projected["draft"]["senses"][0]["part_of_speech"], "numeral");
    sqlx::raw_sql(include_str!(
        "../../migrations/20261221110000_numeral_catalog_code.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let code: String = sqlx::query_scalar("SELECT code FROM catalog.parts_of_speech WHERE id=$1")
        .bind(part)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(code, "numeral");
}

#[sqlx::test]
async fn teaching_review_receipt_is_persisted_without_changing_learning_source(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let author = admin(&pool, PUBLISH).await;
    let recorder = admin(&pool, &["words.access", "words.review_assessment"]).await;
    let (entry_path, entry) = fixture(&state, &pool, author).await;
    let preview = checked(&state, author, &entry_path, 2, 1).await;
    let (status, publication) = full_call(
        &state,
        author,
        "POST",
        &format!("{entry_path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{publication}");

    let entry_id: Uuid = serde_json::from_value(entry["id"].clone()).unwrap();
    let before: (i64, bool) = sqlx::query_as(
        "SELECT wordlist_archive_generation,teaching_eligible FROM learning_source.next_entries WHERE id=$1",
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let input = json!({
        "request_id": Uuid::now_v7(),
        "publication_id": publication["id"],
        "publication_revision": publication["revision"],
        "lifecycle_revision": publication["lifecycle_revision"],
        "reviewer": "测试教研员",
        "reviewed_at": "2026-12-01T10:00:00Z",
        "decision": "同意",
        "source_reference": "测试回执/第一行",
        "batch_reference": "测试首批",
        "note": "测试备注"
    });
    let path = format!("{entry_path}/teaching-review-receipts");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = tsz_rust::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{address}{ROOT}{path}"))
        .header("content-type", "application/json")
        .bearer_auth(
            state
                .admin_token_manager
                .generate(recorder, "admin")
                .unwrap(),
        )
        .body(input.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let receipt: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    server.abort();
    assert_eq!(receipt["reviewer"], "测试教研员");
    assert_eq!(receipt["recorded_by_admin_id"], recorder.to_string());
    assert_eq!(receipt["source_reference"], "测试回执/第一行");
    let (status, reread) = full_call(&state, recorder, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reread}");
    assert_eq!(reread, json!([receipt]));
    let after: (i64, bool) = sqlx::query_as(
        "SELECT wordlist_archive_generation,teaching_eligible FROM learning_source.next_entries WHERE id=$1",
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(after, before);
    let old_reviews: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_source.reviews WHERE entry_id=$1")
            .bind(entry_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old_reviews, 0);
}

async fn teaching_review_fixture(pool: &PgPool) -> (AppState, Uuid, Uuid, String, Value, Value) {
    let state = AppState::for_test(pool.clone());
    let author = admin(pool, PUBLISH).await;
    let recorder = admin(pool, &["words.access", "words.review_assessment"]).await;
    let (entry_path, entry) = fixture(&state, pool, author).await;
    let preview = checked(&state, author, &entry_path, 2, 1).await;
    let (status, publication) = full_call(
        &state,
        author,
        "POST",
        &format!("{entry_path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{publication}");
    (state, author, recorder, entry_path, entry, publication)
}

fn teaching_review_input(publication: &Value) -> Value {
    json!({
        "request_id":Uuid::now_v7(),
        "publication_id":publication["id"],
        "publication_revision":publication["revision"],
        "lifecycle_revision":publication["lifecycle_revision"],
        "reviewer":"测试教研员",
        "reviewed_at":"2026-12-01T10:00:00Z",
        "decision":"同意",
        "source_reference":"测试回执/第一行",
        "batch_reference":"测试首批"
    })
}

#[tokio::test]
#[ignore = "requires the isolated two-version rehearsal in ops/test_teaching_review_history.py"]
async fn teaching_review_preserves_existing_positive_review_generation() {
    use crate::{
        account_deletion_support::call as student_call, learning_tasks_support as learning,
    };
    use std::{path::PathBuf, str::FromStr};
    use tsz_rust::auth::extract::AuthUser;

    let root = PathBuf::from(std::env::var("TSZ_TEACHING_REVIEW_TEST_ROOT").unwrap());
    let url = std::env::var("DATABASE_URL").unwrap();
    let options = sqlx::postgres::PgConnectOptions::from_str(&url).unwrap();
    assert_eq!(options.get_host(), "127.0.0.1");
    assert_eq!(options.get_database(), Some("tsz_teaching_review_history"));
    assert_eq!(
        options.get_port().to_string(),
        std::env::var("TSZ_TEACHING_REVIEW_PG_PORT").unwrap()
    );
    let pool = PgPool::connect(&url).await.unwrap();
    let directory: String = sqlx::query_scalar("SHOW data_directory")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(directory).unwrap(),
        std::fs::canonicalize(root.join("pg")).unwrap()
    );
    assert_eq!(
        std::env::var("TEST_REDIS_URL").unwrap(),
        format!(
            "redis://127.0.0.1:{}/0",
            std::env::var("TSZ_TEACHING_REVIEW_REDIS_PORT").unwrap()
        )
    );
    let fixture: Value =
        serde_json::from_slice(&std::fs::read(root.join("historical-fixture.json")).unwrap())
            .unwrap();
    let entry_path = fixture["entry_path"].as_str().unwrap();
    let entry: Uuid = serde_json::from_value(fixture["entry"]["id"].clone()).unwrap();
    let reviewer: Uuid = serde_json::from_value(fixture["reviewer"].clone()).unwrap();
    let list_id: Uuid = serde_json::from_value(fixture["list_id"].clone()).unwrap();
    let run_id: Uuid = serde_json::from_value(fixture["run"]["id"].clone()).unwrap();
    let student = AuthUser {
        subject: serde_json::from_value(fixture["student"].clone()).unwrap(),
        role: "student".into(),
        security_version: 0,
    };
    let state = AppState::for_test(pool.clone());
    assert!(state.vocabulary_agent.is_none() && state.speech_provider.is_none());
    let generation = || {
        sqlx::query_as::<_, (i64, bool, Option<Uuid>)>("SELECT wordlist_archive_generation,teaching_eligible,current_publication_id FROM learning_source.next_entries WHERE id=$1").bind(entry).fetch_one(&pool)
    };
    let before_generation = generation().await.unwrap();
    assert!(before_generation.0 > 0);
    assert_eq!(
        before_generation.0,
        fixture["approved"]["version"].as_i64().unwrap()
    );
    assert!(before_generation.1);
    assert_eq!(
        before_generation.2,
        Some(serde_json::from_value(fixture["publication"]["id"].clone()).unwrap())
    );
    let assessment_path = format!("{entry_path}/assessment");
    let (status, before_assessment) =
        full_call(&state, reviewer, "GET", &assessment_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{before_assessment}");
    assert_eq!(before_assessment, fixture["approved"]);
    let search_path = "/api/v1/wordlists/suggestions?q=centre";
    let (status, before_search) =
        student_call(&state, &student, "GET", search_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{before_search}");
    assert!(
        before_search["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["entry_id"] == fixture["entry"]["id"])
    );
    let list_path = format!("/api/v1/me/wordlists/{list_id}/items?view=full");
    let (status, before_list) =
        student_call(&state, &student, "GET", &list_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{before_list}");
    let before_questions = learning::questions(&state, &student, &fixture["run"]).await;
    let question_rows = || {
        sqlx::query_scalar::<_, Value>(
            "SELECT to_jsonb(q) FROM learning_questions q WHERE run_id=$1 ORDER BY id",
        )
        .bind(run_id)
        .fetch_all(&pool)
    };
    let answer_rows = || {
        sqlx::query_scalar::<_, Value>(
            "SELECT to_jsonb(a) FROM learning_answers a WHERE run_id=$1 ORDER BY id",
        )
        .bind(run_id)
        .fetch_all(&pool)
    };
    let before_question_rows = question_rows().await.unwrap();
    let before_answer_rows = answer_rows().await.unwrap();
    assert!(!before_question_rows.is_empty() && !before_answer_rows.is_empty());
    let receipt_path = format!("{entry_path}/teaching-review-receipts");
    let (status, receipt) = full_call(
        &state,
        reviewer,
        "POST",
        &receipt_path,
        teaching_review_input(&fixture["publication"]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let (status, saved) = full_call(&state, reviewer, "GET", &receipt_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved, json!([receipt]));
    let (status, after_assessment) =
        full_call(&state, reviewer, "GET", &assessment_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{after_assessment}");
    assert_eq!(after_assessment, before_assessment);
    let (status, replay) = full_call(&state, reviewer, "PUT", &assessment_path, json!({
        "publication_id":fixture["publication"]["id"], "lifecycle_revision":fixture["publication"]["lifecycle_revision"],
        "expected_version":before_assessment["version"], "approved":true
    })).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, before_assessment);
    assert_eq!(generation().await.unwrap(), before_generation);
    assert_eq!(
        student_call(&state, &student, "GET", search_path, Value::Null).await,
        (StatusCode::OK, before_search)
    );
    assert_eq!(
        student_call(&state, &student, "GET", &list_path, Value::Null).await,
        (StatusCode::OK, before_list)
    );
    assert_eq!(
        learning::questions(&state, &student, &fixture["run"]).await,
        before_questions
    );
    assert_eq!(question_rows().await.unwrap(), before_question_rows);
    assert_eq!(answer_rows().await.unwrap(), before_answer_rows);
    pool.close().await;
    println!("positive historical generation, visibility, question and answer snapshots preserved");
}

#[sqlx::test]
async fn teaching_review_accepts_long_unicode_source_reference(pool: PgPool) {
    let (state, _, recorder, entry_path, _, publication) = teaching_review_fixture(&pool).await;
    let path = format!("{entry_path}/teaching-review-receipts");
    let reference: String = (0..1800)
        .map(|index| char::from_u32(0x4e00 + (index * 7919) % 20000).unwrap())
        .collect();
    let mut input = teaching_review_input(&publication);
    input["source_reference"] = json!(reference);
    let (status, saved) = full_call(&state, recorder, "POST", &path, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["source_reference"], input["source_reference"]);
}

#[sqlx::test]
async fn teaching_review_validation_rejects_nul_and_accepts_blank_optional_fields(pool: PgPool) {
    let (state, _, recorder, entry_path, _, publication) = teaching_review_fixture(&pool).await;
    let path = format!("{entry_path}/teaching-review-receipts");
    let anonymous = Request::builder()
        .method("GET")
        .uri(format!("{ROOT}{path}"))
        .body(Body::empty())
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(anonymous)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let mut invalid = teaching_review_input(&publication);
    invalid["source_reference"] = json!("回执\u{0}位置");
    let (invalid_status, _) = full_call(&state, recorder, "POST", &path, invalid).await;
    let mut input = teaching_review_input(&publication);
    input["reviewer"] = json!("  ");
    input["batch_reference"] = json!("");
    input["note"] = json!("  ");
    let (blank_status, saved) = full_call(&state, recorder, "POST", &path, input).await;
    assert_eq!(
        (invalid_status, blank_status),
        (StatusCode::UNPROCESSABLE_ENTITY, StatusCode::OK),
        "{saved}"
    );
    assert!(saved["reviewer"].is_null());
    assert!(saved["batch_reference"].is_null());
    assert!(saved["note"].is_null());
}

#[sqlx::test]
async fn teaching_review_can_record_a_verifiable_source_without_claiming_reviewer_identity(
    pool: PgPool,
) {
    let (state, _, recorder, entry_path, _, publication) = teaching_review_fixture(&pool).await;
    let path = format!("{entry_path}/teaching-review-receipts");
    let mut input = teaching_review_input(&publication);
    input.as_object_mut().unwrap().remove("reviewer");
    input.as_object_mut().unwrap().remove("reviewed_at");
    let (status, saved) = full_call(&state, recorder, "POST", &path, input).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(saved["reviewer"].is_null());
    assert!(saved["reviewed_at"].is_null());
    assert_eq!(saved["source_reference"], "测试回执/第一行");
    assert_eq!(saved["recorded_by_admin_id"], recorder.to_string());
}

#[sqlx::test]
async fn teaching_review_checks_permission_retries_sources_and_lifecycle(pool: PgPool) {
    let (state, author, recorder, entry_path, entry, publication) =
        teaching_review_fixture(&pool).await;
    let reader = admin(&pool, &["words.access"]).await;
    let path = format!("{entry_path}/teaching-review-receipts");
    let input = teaching_review_input(&publication);
    assert_eq!(
        full_call(&state, reader, "POST", &path, input.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        full_call(&state, reader, "GET", &path, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    let mut missing_source = input.clone();
    missing_source["source_reference"] = json!("   ");
    assert_eq!(
        full_call(&state, recorder, "POST", &path, missing_source)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, first) = full_call(&state, recorder, "POST", &path, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        full_call(&state, recorder, "POST", &path, input.clone()).await,
        (StatusCode::OK, first.clone())
    );
    for (field, value) in [
        ("decision", json!("退回")),
        ("batch_reference", json!("其他批次")),
    ] {
        let mut reused = input.clone();
        reused[field] = value;
        assert_eq!(
            full_call(&state, recorder, "POST", &path, reused).await.0,
            StatusCode::CONFLICT
        );
    }
    let other_path = format!("/entries/{}/teaching-review-receipts", Uuid::now_v7());
    assert_eq!(
        full_call(&state, recorder, "POST", &other_path, input.clone())
            .await
            .0,
        StatusCode::CONFLICT
    );
    let mut duplicate = input.clone();
    duplicate["request_id"] = json!(Uuid::now_v7());
    assert_eq!(
        full_call(&state, recorder, "POST", &path, duplicate.clone())
            .await
            .0,
        StatusCode::CONFLICT
    );
    for (field, value) in [
        ("publication_id", json!(Uuid::now_v7())),
        ("publication_revision", json!(999)),
        ("lifecycle_revision", json!(999)),
    ] {
        let mut stale = duplicate.clone();
        stale["source_reference"] = json!("测试回执/其他行");
        stale[field] = value;
        assert_eq!(
            full_call(&state, recorder, "POST", &path, stale).await.0,
            StatusCode::CONFLICT
        );
    }
    let (status, result) = full_call(&state, author, "POST", "/workspace/commands", json!({"request_id":Uuid::now_v7(),"action":"archive","items":[{"entry_id":entry["id"],"base_revision":2,"base_lifecycle_revision":2}]})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    duplicate["source_reference"] = json!("测试回执/归档后");
    assert_eq!(
        full_call(&state, recorder, "POST", &path, duplicate.clone())
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        full_call(&state, recorder, "POST", &path, input.clone()).await,
        (StatusCode::OK, first.clone())
    );
    let (status, result) = full_call(&state, author, "POST", "/workspace/commands", json!({"request_id":Uuid::now_v7(),"action":"restore","items":[{"entry_id":entry["id"],"base_revision":2,"base_lifecycle_revision":3}]})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    duplicate["lifecycle_revision"] = json!(4);
    duplicate["source_reference"] = input["source_reference"].clone();
    let (status, restored) = full_call(&state, recorder, "POST", &path, duplicate).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["lifecycle_revision"], 4);
    let (_, all) = full_call(&state, recorder, "GET", &path, Value::Null).await;
    assert_eq!(all.as_array().unwrap().len(), 2);
    let audit_count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.admin_actions WHERE action='lexicon.teaching_review.record' AND actor_admin_id=$1")
        .bind(recorder).fetch_one(&pool).await.unwrap();
    assert_eq!(audit_count, 2);
}

#[sqlx::test]
async fn teaching_review_concurrent_retries_and_duplicate_sources_are_serialized(pool: PgPool) {
    let (state, _, recorder, entry_path, _, publication) = teaching_review_fixture(&pool).await;
    let path = format!("{entry_path}/teaching-review-receipts");
    let input = teaching_review_input(&publication);
    let (left, right) = tokio::join!(
        full_call(&state, recorder, "POST", &path, input.clone()),
        full_call(&state, recorder, "POST", &path, input.clone()),
    );
    assert_eq!(left.0, StatusCode::OK, "{}", left.1);
    assert_eq!(left, right);
    let other = admin(&pool, &["words.access", "words.review_assessment"]).await;
    let mut left_input = input.clone();
    left_input["request_id"] = json!(Uuid::now_v7());
    left_input["source_reference"] = json!("测试回执/第二行");
    let mut right_input = left_input.clone();
    right_input["request_id"] = json!(Uuid::now_v7());
    let (left, right) = tokio::join!(
        full_call(&state, recorder, "POST", &path, left_input),
        full_call(&state, other, "POST", &path, right_input),
    );
    let mut statuses = [left.0.as_u16(), right.0.as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    let count: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM lexicon_next.teaching_review_receipts),(SELECT count(*) FROM audit.admin_actions WHERE action='lexicon.teaching_review.record')")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(count, (2, 2));
}

async fn wait_for_teaching_review_lock(pool: &PgPool, query: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() AND wait_event_type='Lock' AND position($1 in query)>0)",
            )
            .bind(query)
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("expected SQL statement to wait for a lock");
}

#[sqlx::test]
async fn teaching_review_concurrent_publication_rejects_mixed_versions(pool: PgPool) {
    let (state, author, recorder, entry_path, entry, publication) =
        teaching_review_fixture(&pool).await;
    let mut draft = entry["draft"].clone();
    draft["senses"][0]["definitions"][0]["text"] = json!("the central part of a thing");
    let (status, saved) = full_call(
        &state,
        author,
        "PUT",
        &entry_path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["revision"], 3);
    let preview = checked(&state, author, &entry_path, 3, 2).await;
    let mut blocker = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE learning_source.next_surfaces IN SHARE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let publish_state = state.clone();
    let publish_path = format!("{entry_path}/publications");
    let publish_command = command(&preview);
    let publish = tokio::spawn(async move {
        full_call(
            &publish_state,
            author,
            "POST",
            &publish_path,
            publish_command,
        )
        .await
    });
    wait_for_teaching_review_lock(&pool, "INSERT INTO learning_source.next_surfaces").await;
    let receipt_path = format!("{entry_path}/teaching-review-receipts");
    let mut mixed = teaching_review_input(&publication);
    mixed["lifecycle_revision"] = json!(3);
    let review_state = state.clone();
    let review_path = receipt_path.clone();
    let review = tokio::spawn(async move {
        full_call(&review_state, recorder, "POST", &review_path, mixed).await
    });
    wait_for_teaching_review_lock(&pool, "FOR UPDATE OF e").await;
    blocker.commit().await.unwrap();
    let (status, updated_publication) =
        tokio::time::timeout(std::time::Duration::from_secs(15), publish)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(status, StatusCode::OK, "{updated_publication}");
    assert_ne!(updated_publication["id"], publication["id"]);
    assert_eq!(updated_publication["revision"], 3);
    assert_eq!(updated_publication["lifecycle_revision"], 3);
    let (status, rejected) = tokio::time::timeout(std::time::Duration::from_secs(15), review)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    let (_, receipts) = full_call(&state, recorder, "GET", &receipt_path, Value::Null).await;
    assert_eq!(receipts, json!([]));
}

#[sqlx::test]
async fn teaching_review_down_waits_for_inflight_receipt_before_checking(pool: PgPool) {
    let (state, _, recorder, entry_path, _, publication) = teaching_review_fixture(&pool).await;
    let receipt_path = format!("{entry_path}/teaching-review-receipts");
    let mut blocker = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit.admin_actions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let review_state = state.clone();
    let review_path = receipt_path.clone();
    let input = teaching_review_input(&publication);
    let review = tokio::spawn(async move {
        full_call(&review_state, recorder, "POST", &review_path, input).await
    });
    wait_for_teaching_review_lock(&pool, "INSERT INTO audit.admin_actions").await;
    let migration_pool = pool.clone();
    let down = tokio::spawn(async move {
        let mut transaction = migration_pool.begin().await.unwrap();
        let result = sqlx::raw_sql(include_str!(
            "../../migrations/20261216090000_teaching_review_receipts.down.sql"
        ))
        .execute(&mut *transaction)
        .await;
        match result {
            Ok(_) => transaction.commit().await,
            Err(error) => {
                transaction.rollback().await.unwrap();
                Err(error)
            }
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE relation='lexicon_next.teaching_review_receipts'::regclass AND mode='AccessExclusiveLock' AND NOT granted)")
                .fetch_one(&pool).await.unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("expected down migration to wait for the in-flight receipt");
    blocker.commit().await.unwrap();
    let (status, receipt) = tokio::time::timeout(std::time::Duration::from_secs(15), review)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let migration = tokio::time::timeout(std::time::Duration::from_secs(15), down)
        .await
        .unwrap()
        .unwrap();
    assert!(
        migration.is_err(),
        "down must reject a receipt committed while it waited"
    );
    let (status, receipts) = full_call(&state, recorder, "GET", &receipt_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{receipts}");
    let receipt_id: Uuid = serde_json::from_value(receipt["id"].clone()).unwrap();
    assert_eq!(receipts, json!([receipt]));
    let audit_count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.admin_actions WHERE action='lexicon.teaching_review.record' AND resource_id=$1")
        .bind(receipt_id).fetch_one(&pool).await.unwrap();
    assert_eq!(audit_count, 1);
}

#[sqlx::test]
async fn teaching_review_migration_refuses_to_drop_recorded_receipts(pool: PgPool) {
    let down = include_str!("../../migrations/20261216090000_teaching_review_receipts.down.sql");
    let up = include_str!("../../migrations/20261216090000_teaching_review_receipts.up.sql");
    let mut empty = pool.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *empty).await.unwrap();
    sqlx::raw_sql(up).execute(&mut *empty).await.unwrap();
    empty.rollback().await.unwrap();
    let (state, _, recorder, entry_path, _, publication) = teaching_review_fixture(&pool).await;
    let path = format!("{entry_path}/teaching-review-receipts");
    let (status, recorded) = full_call(
        &state,
        recorder,
        "POST",
        &path,
        teaching_review_input(&publication),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recorded}");
    let receipt_id: Uuid = serde_json::from_value(recorded["id"].clone()).unwrap();
    let update = sqlx::query(
        "UPDATE lexicon_next.teaching_review_receipts SET decision='changed' WHERE id=$1",
    )
    .bind(receipt_id)
    .execute(&pool)
    .await;
    assert!(update.is_err(), "recorded receipt must not be overwritten");
    let mut occupied = pool.begin().await.unwrap();
    assert!(sqlx::raw_sql(down).execute(&mut *occupied).await.is_err());
    occupied.rollback().await.unwrap();
    let (status, receipts) = full_call(&state, recorder, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{receipts}");
    assert_eq!(receipts.as_array().unwrap().len(), 1);
    assert_eq!(receipts[0]["decision"], "同意");
}

#[sqlx::test]
async fn teaching_review_test_purge_removes_only_its_own_receipt_audit(pool: PgPool) {
    let (mut state, author, _, entry_path, entry, publication) =
        teaching_review_fixture(&pool).await;
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'words.review_assessment',$1)")
        .bind(author).execute(&pool).await.unwrap();
    let storage = tsz_rust::platform::storage::ObjectStorageConfig::from_pairs(
        [
            ("OBJECT_STORAGE_SPACES", "speech"),
            ("OBJECT_STORAGE_SPEECH_BACKEND", "oss"),
            (
                "OBJECT_STORAGE_SPEECH_OSS_ENDPOINT",
                "https://example.invalid",
            ),
            ("OBJECT_STORAGE_SPEECH_OSS_REGION", "test"),
            ("OBJECT_STORAGE_SPEECH_OSS_BUCKET", "fixture-bucket"),
            ("OBJECT_STORAGE_SPEECH_OSS_ROOT", "/speech"),
            ("OBJECT_STORAGE_SPEECH_OSS_ACCESS_KEY_ID", "fixture-id"),
            (
                "OBJECT_STORAGE_SPEECH_OSS_ACCESS_KEY_SECRET",
                "fixture-secret",
            ),
            ("OBJECT_STORAGE_SPEECH_PRIVACY", "private"),
            ("OBJECT_STORAGE_SPEECH_MAX_OBJECT_SIZE_BYTES", "1024"),
            ("OBJECT_STORAGE_SPEECH_PRESIGN_TTL_SECONDS", "60"),
            ("OBJECT_STORAGE_SPEECH_CACHE_CONTROL", "none"),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned())),
    )
    .unwrap();
    let mut settings = [
        ("TEST_RESOURCES_OSS_ENDPOINT", "https://example.invalid"),
        ("TEST_RESOURCES_OSS_REGION", "test"),
        ("TEST_RESOURCES_OSS_ACCESS_KEY_ID", "fixture-id"),
        ("TEST_RESOURCES_OSS_ACCESS_KEY_SECRET", "fixture-secret"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .to_vec();
    settings.push(("TEST_RESOURCES_ADMIN_IDS".into(), author.to_string()));
    state.test_resources = Some(std::sync::Arc::new(
        tsz_rust::test_resources::TestResourcesConfig::from_pairs(&settings, &storage)
            .unwrap()
            .unwrap(),
    ));
    state.test_resource_purge_enabled = true;
    let run = "teaching-review-fixture";
    let entry_id: Uuid = serde_json::from_value(entry["id"].clone()).unwrap();
    sqlx::query("INSERT INTO lexicon_next.test_resource_runs(run_id,actor_id) VALUES($1,$2)")
        .bind(run)
        .bind(author)
        .execute(&pool)
        .await
        .unwrap();
    tsz_rust::test_resources::register_entry(
        &mut pool.acquire().await.unwrap(),
        run,
        author,
        entry_id,
    )
    .await
    .unwrap();
    let assets: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon_next.publication_audio_references WHERE publication_id=$1",
    )
    .bind(serde_json::from_value::<Uuid>(publication["id"].clone()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(assets, 0);
    let path = format!("{entry_path}/teaching-review-receipts");
    let input = teaching_review_input(&publication);
    assert_eq!(
        request(&state, author, "POST", &path, &input, &[]).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, receipt) = request(
        &state,
        author,
        "POST",
        &path,
        &input,
        &[("x-tsz-test-run", run)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let receipt_id: Uuid = serde_json::from_value(receipt["id"].clone()).unwrap();
    let mut tx = pool.begin().await.unwrap();
    tsz_rust::admin::permissions::service::audit(
        &mut tx,
        author,
        Uuid::now_v7(),
        "other.action",
        "other_resource",
        receipt_id,
        json!({}),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let archive = json!({"request_id":Uuid::now_v7(),"action":"archive","items":[{"entry_id":entry_id,"base_revision":2,"base_lifecycle_revision":2}]});
    let (status, result) = request(
        &state,
        author,
        "POST",
        "/workspace/commands",
        &archive,
        &[("x-tsz-test-run", run)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let purge = json!({"request_id":Uuid::now_v7(),"entry_ids":[entry_id]});
    let (status, result) = request(
        &state,
        author,
        "POST",
        "/test-resources/purge",
        &purge,
        &[("x-tsz-test-run", run)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let remaining: (i64,i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM lexicon_next.teaching_review_receipts WHERE id=$1), (SELECT count(*) FROM audit.admin_actions WHERE resource_id=$1 AND action='lexicon.teaching_review.record'), (SELECT count(*) FROM audit.admin_actions WHERE resource_id=$1 AND action='other.action')")
        .bind(receipt_id).fetch_one(&pool).await.unwrap();
    assert_eq!(remaining, (0, 0, 1));
}

#[sqlx::test]
async fn sense_group_subtitles_survive_legacy_writes_and_publication(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (path, original) = fixture(&state, &pool, actor).await;
    let (_, capabilities) = full_call(&state, actor, "GET", "/capabilities", Value::Null).await;
    let (_, legacy_caps) = full_call(
        &state,
        actor,
        "GET",
        "/capabilities?legacy-subtitles",
        Value::Null,
    )
    .await;

    let mut draft = original["draft"].clone();
    draft["sense_groups"][0]["subtitle_zh"] = json!("空间用法");
    draft["sense_groups"][0]["subtitle_en"] = json!("Spatial use");
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(capabilities["sense_group_subtitles"], true);
    assert!(legacy_caps.get("sense_group_subtitles").is_none());

    let legacy_path = format!("{path}?legacy-subtitles");
    let (_, legacy) = full_call(&state, actor, "GET", &legacy_path, Value::Null).await;
    assert!(
        legacy["draft"]["sense_groups"][0]
            .get("subtitle_zh")
            .is_none()
    );
    let mut legacy_draft = legacy["draft"].clone();
    legacy_draft["sense_groups"][0]["name_zh"] = json!("地点");
    let (status, result) = full_call(
        &state,
        actor,
        "PUT",
        &legacy_path,
        json!({"expected_revision":3,"draft":legacy_draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert!(
        result["draft"]["sense_groups"][0]
            .get("subtitle_en")
            .is_none()
    );
    let (_, fresh) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(fresh["draft"]["sense_groups"][0]["name_zh"], "地点");
    assert_eq!(fresh["draft"]["sense_groups"][0]["subtitle_zh"], "空间用法");
    assert_eq!(
        fresh["draft"]["sense_groups"][0]["subtitle_en"],
        "Spatial use"
    );
    assert_eq!(
        fresh["draft"]["senses"][0]["sense_group_id"],
        original["draft"]["senses"][0]["sense_group_id"]
    );

    let preview = checked(&state, actor, &path, 4, 1).await;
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
    let publication_path = format!("{path}/publication");
    let (_, fresh_publication) =
        full_call(&state, actor, "GET", &publication_path, Value::Null).await;
    let (_, legacy_publication) = full_call(
        &state,
        actor,
        "GET",
        &format!("{publication_path}?legacy-subtitles"),
        Value::Null,
    )
    .await;
    assert_eq!(
        fresh_publication["current"]["snapshot"]["draft"]["sense_groups"][0]["subtitle_en"],
        "Spatial use"
    );
    assert!(
        legacy_publication["current"]["snapshot"]["draft"]["sense_groups"][0]
            .get("subtitle_en")
            .is_none()
    );

    let mut draft = fresh["draft"].clone();
    draft["sense_groups"][0]["subtitle_zh"] = json!("  ");
    let (status, cleared) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":4,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let (_, fresh) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert!(
        fresh["draft"]["sense_groups"][0]
            .get("subtitle_zh")
            .is_none()
    );
    assert_eq!(
        fresh["draft"]["sense_groups"][0]["subtitle_en"],
        "Spatial use"
    );
}

async fn assert_form_type_in_use(state: &AppState, actor: Uuid, form_type: Uuid) {
    let request = Request::builder()
        .method("DELETE")
        .uri(format!(
            "/api/v1/admin/settings/form-types/{form_type}?base_revision=1"
        ))
        .header(
            "authorization",
            format!(
                "Bearer {}",
                state.admin_token_manager.generate(actor, "admin").unwrap()
            ),
        )
        .body(Body::empty())
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "form_type_in_use");
    assert_eq!(body["meta"]["usage_count"], 1);
}

#[path = "publications_form_audio.rs"]
mod form_audio;

#[sqlx::test]
async fn dedicated_form_binding_survives_save_and_enters_dictionary(pool: PgPool) {
    use crate::account_deletion_support::{call as student_call, setup_bound};
    let (state, student) = setup_bound(&pool).await;
    let actor = admin(&pool, PUBLISH).await;
    let (path, entry) = fixture(&state, &pool, actor).await;
    let mut draft = entry["draft"].clone();
    let group = &mut draft["form_editor"]["pos"][0]["form_groups"][0];
    let group_id = group["id"].clone();
    group["scope"] = json!("dedicated");
    draft["senses"][0]["form_group_ids"] = json!([group_id]);

    let dedicated_path = format!("{path}?dedicated-forms");
    let mut invalid = draft.clone();
    invalid["senses"][0]["form_group_ids"] = json!([Uuid::now_v7()]);
    let (status, problem) = full_call(
        &state,
        actor,
        "PUT",
        &dedicated_path,
        json!({"expected_revision":entry["revision"],"draft":invalid}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &dedicated_path,
        json!({"expected_revision":entry["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, loaded) = full_call(&state, actor, "GET", &dedicated_path, Value::Null).await;
    assert_eq!(
        loaded["draft"]["senses"][0]["form_group_ids"],
        json!([group_id])
    );

    let (_, legacy) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert!(legacy["draft"]["senses"][0].get("form_group_ids").is_none());
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":legacy["revision"],"draft":legacy["draft"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let preview = checked(&state, actor, &path, saved["revision"].as_i64().unwrap(), 1).await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications?dedicated-forms"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(
        published["snapshot"]["draft"]["senses"][0]["form_group_ids"],
        json!([group_id])
    );
    let detail = format!(
        "/api/v1/dictionary/entries/{}",
        entry["id"].as_str().unwrap()
    );
    let (status, dictionary) = student_call(&state, &student, "GET", &detail, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{dictionary}");
    assert_eq!(
        dictionary["content"]["pos"][0]["forms"][0]["sense_ids"],
        json!([entry["draft"]["senses"][0]["id"]]),
        "{dictionary}"
    );

    let (_, published_legacy) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert!(
        published_legacy["current"]["snapshot"]["draft"]["senses"][0]
            .get("form_group_ids")
            .is_none()
    );

    let mut restored = published["snapshot"]["draft"].clone();
    restored["senses"][0]["form_group_ids"] = json!([]);
    restored["form_editor"]["pos"][0]["form_groups"][0]["scope"] = json!("general");
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &dedicated_path,
        json!({"expected_revision":saved["revision"],"draft":restored}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["draft"]["senses"][0]["form_group_ids"], json!([]));
    let (_, frozen) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication?dedicated-forms"),
        Value::Null,
    )
    .await;
    assert_eq!(
        frozen["current"]["snapshot"]["draft"]["senses"][0]["form_group_ids"],
        json!([group_id])
    );
}

#[sqlx::test]
async fn reading_spelling_audio_round_trips_in_next_draft_and_publication(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (path, entry) = fixture(&state, &pool, actor).await;
    let (_, capabilities) = full_call(&state, actor, "GET", "/capabilities", Value::Null).await;
    assert_eq!(capabilities["reading_spelling_speech"], true);
    let mut draft = entry["draft"].clone();
    let editor = &mut draft["form_editor"];
    let reading_path = "/contents/0/regional_variants/uk/pronunciations";
    let rows = editor
        .pointer_mut(reading_path)
        .unwrap()
        .as_array_mut()
        .unwrap();
    let slot = Uuid::now_v7();
    let mut sibling = rows[0].clone();
    sibling["id"] = json!(slot);
    sibling["style"] = json!("citation");
    sibling["dict_phonetic"] = json!("sɛntə");
    sibling["actual_pron"] = json!("sɛntə");
    rows.push(sibling);
    let mut assets = Vec::new();
    for row in rows {
        let asset = Uuid::now_v7();
        let metadata: Value = sqlx::query_scalar("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$2,'audio/mpeg',3,'en-GB','female','fixture.mp3',$3) RETURNING jsonb_build_object('id',id,'locale',locale,'gender',gender,'content_type',content_type,'size_bytes',size_bytes,'original_name',original_name,'created_at',created_at,'is_default',true)")
            .bind(asset).bind(format!("local-fixture/{asset}")).bind(actor).fetch_one(&pool).await.unwrap();
        row["synthesis"] = json!({"alphabet":"ipa","ipa":"","ups":"","uk":{"source":"spelling","ipa":"","ups":"","spelling_speech":{
            "content":{"version":2,"text":"centre","annotations":[]},"voice_profile":{"voices":[]},"audio_assets":[metadata]
        }}});
        assets.push(json!(asset));
    }
    editor["pos"][0]["forms"][0]["regional_bindings"]["uk"]["pronunciations"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":Uuid::now_v7(),"content_slot_id":slot}));

    let assert_readings = |draft: &Value| {
        let rows = draft["form_editor"]
            .pointer(reading_path)
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), assets.len());
        for (row, asset) in rows.iter().zip(&assets) {
            assert_eq!(
                row["synthesis"]["uk"]["spelling_speech"]["audio_assets"][0]["id"],
                *asset
            );
        }
    };
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":entry["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_readings(&saved["draft"]);
    let mismatched = definition_recording(&pool, actor, "en-US").await;
    let mut invalid = saved["draft"].clone();
    invalid["form_editor"].pointer_mut(reading_path).unwrap()[0]["synthesis"]["uk"]["spelling_speech"]
        ["audio_assets"][0]["id"] = mismatched["id"].clone();
    let (status, problem) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":saved["revision"],"draft":invalid}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(
        problem["field_issues"][0]["field"],
        "synthesis.uk.spelling_speech"
    );
    let legacy_path = format!("{path}?legacy-spelling");
    let (_, legacy) = full_call(&state, actor, "GET", &legacy_path, Value::Null).await;
    assert_eq!(legacy["revision"], saved["revision"]);
    let mut draft = legacy["draft"].clone();
    let rows = draft["form_editor"]
        .pointer_mut(reading_path)
        .unwrap()
        .as_array_mut()
        .unwrap();
    assert!(
        rows.iter()
            .all(|row| row["synthesis"]["uk"].get("spelling_speech").is_none())
    );
    rows[0]["dict_phonetic"] = json!("sɛn.tə");
    let (status, compatibility_save) = full_call(
        &state,
        actor,
        "PUT",
        &legacy_path,
        json!({"expected_revision":legacy["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{compatibility_save}");
    let (_, loaded) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_readings(&loaded["draft"]);

    let preview = checked(
        &state,
        actor,
        &path,
        loaded["revision"].as_i64().unwrap(),
        1,
    )
    .await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    let (status, publication) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{publication}");
    let (_, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_readings(&read["current"]["snapshot"]["draft"]);
    let (_, legacy_publication) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication?legacy-spelling"),
        Value::Null,
    )
    .await;
    let legacy_editor = &legacy_publication["current"]["snapshot"]["draft"]["form_editor"];
    assert!(
        legacy_editor
            .pointer(reading_path)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["synthesis"]["uk"].get("spelling_speech").is_none())
    );
}

#[sqlx::test]
async fn reading_spelling_retains_existing_inherited_audio_after_recommendation_change(
    pool: PgPool,
) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (path, entry) = fixture(&state, &pool, actor).await;
    tsz_rust::speech::preview::PreviewRepository::new(pool.clone())
        .ensure_catalog_voices()
        .await
        .unwrap();
    let alias = "en-gb-sonianeural";
    let version = Uuid::now_v7();
    let group = Uuid::now_v7();
    let groups = |rate: i16| {
        json!([{"id":group,"name":"word","areas":["word"],"uk":[{
            "id":version,"name":"自然","voice_alias":alias,"selected":true,
            "parameters":{"rate_percent":rate,"pitch_semitones":0,"volume_percent":85,"style":null}
        }],"us":[]}])
    };
    sqlx::query("UPDATE speech.dubbing_groups SET groups=$1 WHERE singleton")
        .bind(groups(-10))
        .execute(&pool)
        .await
        .unwrap();
    let asset = definition_recording(&pool, actor, "en-GB").await;
    let content = json!({"version":2,"text":"centre","annotations":[]});
    sqlx::query("INSERT INTO lexicon.audio_generations(asset_id,request_id,created_by_admin_id,input_hash,source,voice,resolved_content,state) VALUES($1,$2,$3,$4,$5,$6,$7,'ready')")
        .bind(Uuid::parse_str(asset["id"].as_str().unwrap()).unwrap())
        .bind(Uuid::now_v7()).bind(actor).bind(vec![0u8;32])
        .bind(json!({"kind":"text","content":content,"form_links":[]}))
        .bind(json!({"version_id":version,"voice_id":alias,"locale":"en-GB","rate_percent":-10,"pitch_semitones":0,"volume_percent":85,"style":""}))
        .bind(&content).execute(&pool).await.unwrap();
    let mut draft = entry["draft"].clone();
    let row = "/form_editor/contents/0/regional_variants/uk/pronunciations/0";
    draft.pointer_mut(row).unwrap()["synthesis"] = json!({
        "alphabet":"ipa","ipa":"","ups":"","uk":{"source":"spelling","ipa":"","ups":"",
            "spelling_speech":{"content":content,"voice_profile":{
                "dubbing":{"area":"word","uk":{"mode":"inherit"},"us":{"mode":"inherit"}},
                "voices":[{"version_id":version,"version_name":"自然","voice_id":alias,"locale":"en-GB",
                    "rate_percent":-10,"volume_percent":85,"enabled":true,"audio_asset_id":asset["id"]}]
            }}
        }
    });
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":entry["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    sqlx::query("UPDATE speech.dubbing_groups SET groups=$1 WHERE singleton")
        .bind(groups(-20))
        .execute(&pool)
        .await
        .unwrap();
    let mut draft = saved["draft"].clone();
    draft.pointer_mut(row).unwrap()["dict_phonetic"] = json!("sɛn.tə");
    let (status, edited) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":saved["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");

    draft.pointer_mut(row).unwrap()["synthesis"]["uk"]["spelling_speech"]["voice_profile"]["voices"]
        [0]["volume_percent"] = json!(75);
    let (status, rejected) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":edited["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["meta"]["code"], "speech_recommendation_changed");
}

#[sqlx::test]
async fn phrase_form_groups_round_trip_and_publish(pool: PgPool) {
    let pos_id = Uuid::now_v7();
    let plural_id = Uuid::now_v7();
    sqlx::query("INSERT INTO catalog.parts_of_speech (id, kind, code, name_zh, name_en, short_name_zh, abbreviation, full_name_en) VALUES ($1, 'phrase', 'phrase_noun', '名词性成分', 'Nominal constituent', '名词性成分', 'np.', 'nominal constituent')")
        .bind(pos_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO catalog.form_types (id, part_of_speech_id, code, name_zh, name_en, short_name_zh, abbreviation, full_name_en) VALUES ($1, $2, 'phrase_noun_plural', '复数', 'Plural', '复数', 'pl.', 'plural')")
        .bind(plural_id).bind(pos_id).execute(&pool).await.unwrap();
    let mut permissions = PUBLISH.to_vec();
    permissions.extend(["lexicon_settings.access", "lexicon_settings.delete"]);
    let actor = admin(&pool, &permissions).await;
    let state = AppState::for_test(pool);
    let (status, entry) = full_call(
        &state,
        actor,
        "POST",
        "/entries",
        json!({"target_language":"en","kind":"phrase","headword":"city centre"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{entry}");
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());

    let mut editor = form_editor();
    editor["pos"][0]["pos"] = json!("phrase_noun");
    editor["contents"][0]["regional_variants"]["uk"]["spelling"] = json!("city centre");
    editor["contents"][0]["regional_variants"]["us"]["spelling"] = json!("city center");
    let mut plural = form_editor();
    plural["contents"][0]["regional_variants"]["uk"]["spelling"] = json!("city centres");
    plural["contents"][0]["regional_variants"]["us"]["spelling"] = json!("city centers");
    plural["pos"][0]["forms"][0]["form_type"] = json!("phrase_noun_plural");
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

    let group = Uuid::now_v7();
    let content = json!({
        "schema_version":1,"headword":"city centre","forms":[],"form_editor":editor,
        "sense_groups":[{"id":group,"name_zh":"中心城区","name_en":"central district"}],
        "senses":[{"id":Uuid::now_v7(),"part_of_speech":"phrase_noun","level":"A1","sense_group_id":group,"equivalents":[],
            "definitions":[
                {"id":Uuid::now_v7(),"locale":"en","style":"definition","text":"the central part of a city","level":"A1","grammar_unbound":true},
                {"id":Uuid::now_v7(),"locale":"zh-Hans","style":"definition","text":"市中心","level":"A1","grammar_unbound":true}
            ]
        }]
    });
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":1,"draft":content}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_form_type_in_use(&state, actor, plural_id).await;
    let (status, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(
        reopened["draft"]["form_editor"],
        saved["draft"]["form_editor"]
    );
    assert_eq!(
        reopened["draft"]["form_editor"]["pos"][0]["form_groups"],
        editor["pos"][0]["form_groups"]
    );
    let preview = checked(&state, actor, &path, 2, 1).await;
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
    assert_form_type_in_use(&state, actor, plural_id).await;
    let (status, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["status"], "published");
    assert_eq!(
        read["current"]["snapshot"]["draft"]["form_editor"],
        reopened["draft"]["form_editor"]
    );

    let mut updated = reopened["draft"].clone();
    let updated_editor = &mut updated["form_editor"];
    updated_editor["contents"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    for field in ["forms", "form_groups"] {
        updated_editor["pos"][0][field]
            .as_array_mut()
            .unwrap()
            .truncate(1);
    }
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":updated}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_form_type_in_use(&state, actor, plural_id).await;
}

#[sqlx::test]
async fn removed_grammar_variants_lose_current_links_and_keep_publication(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (_, target) = fixture(&state, &pool, actor).await;
    let (path, source) = fixture(&state, &pool, actor).await;
    let mut content = source["draft"].clone();
    let pos = &target["draft"]["form_editor"]["pos"][0];
    let form = &pos["forms"][0];
    let variants: Vec<_> = [("en-GB", "uk"), ("en-US", "us")]
        .iter()
        .map(|(locale, dialect)| json!({
            "id":Uuid::now_v7(), "locale":locale, "content":{"version":2,"text":"centre","annotations":[]},
            "form_links":[{
                "id":Uuid::now_v7(),"source_segments":[{"start":0,"end":6,"surface":"centre"}],
                "target_source":"lexicon_next","target_word_id":target["id"],"target_pos_id":pos["pos_id"],
                "target_form_id":form["id"],"target_variant_id":form["regional_bindings"][*dialect]["id"],
                "target_dialect":dialect
            }]
        }))
        .collect();
    content["grammar_structures"] = json!([{
        "id":Uuid::now_v7(),"part_of_speech":"noun","sub_pos":content["senses"][0]["sub_pos"],"variants":variants
    }]);
    let save = |path, revision, draft| {
        full_call(
            &state,
            actor,
            "PUT",
            path,
            json!({"expected_revision":revision,"draft":draft}),
        )
    };
    let (status, saved) = save(&path, 2, content).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let preview = checked(&state, actor, &path, 3, 1).await;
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
    let frozen = &published["snapshot"]["draft"]["grammar_structures"];
    assert_eq!(frozen, &saved["draft"]["grammar_structures"]);

    let legacy_path = format!("{path}?legacy-links");
    let (status, legacy) = full_call(&state, actor, "GET", &legacy_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let mut edited = legacy["draft"].clone();
    let grammar = edited["grammar_structures"][0].clone();
    assert!(grammar["variants"][0].get("form_links").is_none());
    edited["grammar_structures"][0]["variants"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let (status, result) = save(&legacy_path, 3, edited).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(
        reopened["draft"]["grammar_structures"][0]["variants"][0]["form_links"],
        frozen[0]["variants"][1]["form_links"]
    );
    let source_id: Uuid = source["id"].as_str().unwrap().parse().unwrap();
    let count_current = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM lexicon_next.grammar_form_links WHERE entry_id=$1",
        )
        .bind(source_id)
        .fetch_one(&pool)
    };
    assert_eq!(
        count_current().await.unwrap(),
        1,
        "deleting one variant must remove its current link"
    );

    let mut cleared = reopened["draft"].clone();
    cleared["grammar_structures"] = json!([]);
    let (status, result) = save(&path, 4, cleared).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(
        count_current().await.unwrap(),
        0,
        "clearing all grammar must remove the remaining link"
    );
    let mut restored = result["draft"].clone();
    restored["grammar_structures"] = json!([grammar]);
    let (status, result) = save(&path, 5, restored).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(reopened["draft"]["grammar_structures"], json!([grammar]));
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

#[sqlx::test]
async fn publication_freezes_content_replays_and_preserves_history(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let single = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(2))
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let state = AppState::for_test(single);
    let (path, saved) = fixture(&state, &pool, actor).await;
    let preview = checked(&state, actor, &path, 2, 1).await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    assert!(
        !preview["warnings"].as_array().unwrap().is_empty(),
        "text publication must warn about missing audio"
    );
    let input = command(&preview);
    let url = format!("{path}/publications");
    let ((status, published), (replay_status, replay)) = tokio::join!(
        full_call(&state, actor, "POST", &url, input.clone()),
        full_call(&state, actor, "POST", &url, input.clone())
    );
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(replay_status, StatusCode::OK, "{replay}");
    assert_eq!(published, replay);
    assert_eq!(published["snapshot"]["draft"], saved["draft"]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM lexicon_next.publications")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    let (_, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(read["status"], "published");
    assert_eq!(read["has_unpublished_changes"], false);
    assert_eq!(read["current"], published);
    let id = saved["id"].as_str().unwrap();
    let (_, old_row) = call(
        &state,
        Some(actor),
        "GET",
        &format!("/workspace/entries/{id}"),
        Value::Null,
    )
    .await;
    let (_, new_row) = full_call(
        &state,
        actor,
        "GET",
        &format!("/workspace/entries/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        old_row["status"], "draft",
        "old strict enum remains compatible"
    );
    assert_eq!(new_row["status"], "published");
    let (_, list) = full_call(
        &state,
        actor,
        "GET",
        "/workspace/entries?status=published",
        Value::Null,
    )
    .await;
    assert_eq!(list["items"][0]["id"], saved["id"]);
    let mut changed = saved["draft"].clone();
    changed["headword"] = json!("changed draft");
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":2,"draft":changed})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(read["has_unpublished_changes"], true);
    assert_eq!(
        read["current"], published,
        "later saves cannot mutate a publication"
    );
    let mut stale = input.clone();
    stale["request_id"] = json!(Uuid::now_v7());
    assert_eq!(
        full_call(&state, actor, "POST", &url, stale).await.0,
        StatusCode::CONFLICT
    );
    // Fresh authorization is required even when replaying a successful command.
    sqlx::query(
        "DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.publish'",
    )
    .bind(actor)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        full_call(&state, actor, "POST", &url, input).await.0,
        StatusCode::FORBIDDEN
    );
}

#[sqlx::test]
async fn publication_rejects_incomplete_foreign_archived_and_stale_drafts(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let other = admin(&pool, PUBLISH).await;
    let editor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool.clone());
    let initial = create(&state, actor).await;
    let path = format!("/entries/{}", initial["id"].as_str().unwrap());
    let preview = checked(&state, actor, &path, 1, 1).await;
    assert_eq!(preview["can_publish"], false);
    assert!(
        preview["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["field"] == "senses")
    );
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publications"),
            command(&preview)
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for person in [other, editor] {
        assert_eq!(
            full_call(
                &state,
                person,
                "POST",
                &format!("{path}/publication-preview"),
                json!({"base_revision":1,"base_lifecycle_revision":1})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publication-preview"),
            json!({"base_revision":2,"base_lifecycle_revision":1})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, archived) = call(&state, Some(actor), "POST", "/workspace/commands", json!({"request_id":Uuid::now_v7(),"action":"archive","items":[{"entry_id":initial["id"],"base_revision":1,"base_lifecycle_revision":1}]})).await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publication-preview"),
            json!({"base_revision":1,"base_lifecycle_revision":2})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM lexicon_next.publications")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test]
async fn publication_binds_shared_sentence_versions_and_permissions(pool: PgPool) {
    let mut grants = PUBLISH.to_vec();
    grants.extend([
        "sentences.access",
        "sentences.create",
        "sentences.edit",
        "sentences.publish",
    ]);
    let actor = admin(&pool, &grants).await;
    let state = AppState::for_test(pool.clone());
    let (path, saved) = fixture(&state, &pool, actor).await;
    let domain = equivalent_taxonomy(&pool, "domains", "published").await;
    let sentence = Uuid::now_v7();
    let mut variant = json!({"id":Uuid::now_v7(),"locale":"en-GB","level":"A1","content":{"version":2,"text":"Meet me in the centre.","annotations":[]},"translations":[],"metadata":{"register_ids":[],"domain_ids":[domain],"sources":[]}});
    variant["translations"] = json!([{"id":Uuid::now_v7(),"locale":"zh-Hans","style":"balanced_fluency","content":{"version":2,"text":"在中心见。","annotations":[]}}]);
    variant["associations"] = json!([{
        "id":Uuid::now_v7(),
        "source_dialect":"uk",
        "source_segments":[{"start":15,"end":21,"surface":"centre"}],
        "target":{"state":"entry_only","target_source":"lexicon_next","target_entry_id":saved["id"]}
    }]);
    let (status, created) = full_call(&state, actor, "POST", "/sentences", json!({"id":sentence,"target_language":"en","target_locale":"en-GB","medium_locale":"zh-Hans","variant":variant})).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let mut content = saved["draft"].clone();
    content["senses"][0]["sentence_ids"] = json!([sentence]);
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":2,"draft":content})
        )
        .await
        .0,
        StatusCode::OK
    );
    let old_preview = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(old_preview["can_publish"], true, "{old_preview}");
    let mut changed = variant.clone();
    changed["content"]["text"] = json!("The centre is nearby.");
    changed["associations"][0]["source_segments"] =
        json!([{"start":4,"end":10,"surface":"centre"}]);
    assert_eq!(full_call(&state, actor, "PUT", &format!("/sentences/{sentence}"), json!({"expected_revision":1,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":changed})).await.0, StatusCode::OK);
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publications"),
            command(&old_preview)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let preview = checked(&state, actor, &path, 3, 1).await;
    let publish_request = command(&preview);
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        publish_request.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(
        published["snapshot"]["sentence_resources"][0]["revision"],
        2
    );
    let summary_url = format!(
        "/workspace/entry-states?entry_ids={}",
        saved["id"].as_str().unwrap()
    );
    let stamps_url = format!("{summary_url}&include_sentences=true");
    let (code, states) = full_call(&state, actor, "GET", &stamps_url, Value::Null).await;
    assert_eq!(code, StatusCode::OK, "{states}");
    let summary = &states["items"][0];
    assert_eq!(
        summary["current"],
        json!({"id":published["id"],"revision":3})
    );
    assert_eq!(summary["has_unpublished_changes"], false);
    assert_eq!(
        summary["sentence_revisions"],
        json!([{"id":sentence,"revision":2}])
    );
    let references = format!("{path}/inbound-references");
    let (status, both) = full_call(&state, actor, "GET", &references, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{both}");
    assert_eq!(both["total"], 1);
    assert_eq!(both["items"][0]["in_draft"], true);
    assert_eq!(both["items"][0]["in_publication"], true);

    let mut without_metadata = variant.clone();
    without_metadata["associations"] = json!([]);
    without_metadata["metadata"] = json!({"register_ids":[],"domain_ids":[],"sources":[]});
    assert_eq!(full_call(&state, actor, "PUT", &format!("/sentences/{sentence}"), json!({"expected_revision":2,"target_locale":"en-GB","medium_locale":"zh-Hans","variant":without_metadata})).await.0, StatusCode::OK);
    let (status, frozen) = full_call(&state, actor, "GET", &references, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    assert_eq!(frozen["total"], 1);
    assert_eq!(frozen["items"][0]["kind"], "sentence");
    assert_eq!(frozen["items"][0]["in_draft"], false);
    assert_eq!(frozen["items"][0]["in_publication"], true);
    assert_eq!(frozen["items"][0]["source_text"], "The centre is nearby.");
    let reader = admin(&pool, &["words.access"]).await;
    let (status, limited) = full_call(&state, reader, "GET", &references, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{limited}");
    assert_eq!(limited["total"], 0);
    assert_eq!(limited["items"], json!([]));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM lexicon_next.sentence_taxonomy_refs WHERE taxonomy_id=$1"
        )
        .bind(domain)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    let (code, limited) = full_call(&state, reader, "GET", &summary_url, Value::Null).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(limited["items"][0]["has_unpublished_changes"], true);
    assert!(limited["items"][0].get("sentence_revisions").is_none());
    assert!(!limited.to_string().contains(&sentence.to_string()));
    assert_eq!(
        full_call(&state, reader, "GET", &stamps_url, Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, latest) = full_call(&state, actor, "GET", &stamps_url, Value::Null).await;
    assert_eq!(
        latest["items"][0]["sentence_revisions"],
        json!([{"id":sentence,"revision":3}])
    );
    assert_eq!(latest["items"][0]["revision"], 3);
    let (_, read) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(read["current"], published);
    assert_eq!(read["has_unpublished_changes"], true);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM lexicon_next.publication_taxonomy_refs WHERE taxonomy_id=$1"
        )
        .bind(domain)
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
    assert!(
        sqlx::query("DELETE FROM catalog.lexicon_taxonomies WHERE id=$1")
            .bind(domain)
            .execute(&pool)
            .await
            .is_err()
    );
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.publish'").bind(actor).execute(&pool).await.unwrap();
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publication-preview"),
            json!({"base_revision":3,"base_lifecycle_revision":2})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    let (status, restricted) = full_call(
        &state,
        reader,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restricted}");
    assert_eq!(restricted["has_unpublished_changes"], true);
    let restricted = &restricted["current"];
    assert_eq!(restricted["snapshot"]["sentence_resources"], json!([]));
    assert!(
        restricted["snapshot"]["draft"]["senses"][0]
            .get("sentence_ids")
            .is_none()
    );
    let sense_id = content["senses"][0]["id"].as_str().unwrap();
    assert_eq!(
        restricted["sentence_texts"],
        json!({
            "by_sense": [{"sense_id":sense_id, "example_indices":[0]}],
            "examples": [[{"locale":"en-GB","text":"The centre is nearby.","translations":[{"locale":"zh-Hans","text":"在中心见。"}]}]]
        })
    );
    let (_, legacy) = call(
        &state,
        Some(reader),
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert!(legacy["current"].get("sentence_texts").is_none());
    assert_eq!(
        legacy["current"]["snapshot"]["sentence_resources"],
        json!([])
    );
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.access'").bind(actor).execute(&pool).await.unwrap();
    let (status, replay) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        publish_request,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(&replay, restricted);
    let full_reader = admin(&pool, &["words.access", "sentences.access"]).await;
    // A frozen resource may outlive the live sentence; its disappearance is an unpublished change.
    sqlx::query("DELETE FROM lexicon_next.sentence_references WHERE sentence_id=$1")
        .bind(sentence)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM lexicon_next.sentences WHERE id=$1")
        .bind(sentence)
        .execute(&pool)
        .await
        .unwrap();
    let (status, missing) = full_call(
        &state,
        full_reader,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{missing}");
    assert_eq!(missing["current"], published);
    assert_eq!(missing["has_unpublished_changes"], true);
}

#[sqlx::test]
async fn published_audio_survives_draft_removal_and_reclamation(pool: PgPool) {
    use std::{sync::Arc, time::Duration};
    use tsz_rust::platform::storage::{
        MemoryAdapter, ObjectStore, StoragePolicy, StoragePrivacy, StorageSpace,
    };
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (path, saved) = fixture(&state, &pool, actor).await;
    let asset = Uuid::now_v7();
    let key = format!("tshb-test-assets/temporary-tests/next-publish-20261116/audio/{asset}.mp3");
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id,created_at) VALUES($1,$2,$2,'audio/mpeg',3,'en-GB','female','fixture.mp3',$3,now()-interval '100 days')").bind(asset).bind(key).bind(actor).execute(&pool).await.unwrap();
    let mut content = saved["draft"].clone();
    content["senses"][0]["definitions"][0]["content"] =
        json!({"version":2,"text":content["senses"][0]["definitions"][0]["text"],"annotations":[]});
    content["senses"][0]["definitions"][0]["audio_assets"] = json!([{"id":asset,"locale":"en-GB","gender":"female","content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,"original_name":"fixture.mp3","created_at":"2026-11-01T00:00:00Z"}]);
    let (status, with_audio) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":content}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{with_audio}");
    // A ready asset owned by another entry must still block publication.
    let other = create(&state, actor).await;
    let other_id: Uuid = serde_json::from_value(other["id"].clone()).unwrap();
    let entry_id: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    sqlx::query("UPDATE lexicon_next.audio_asset_references SET entry_id=$2 WHERE asset_id=$1")
        .bind(asset)
        .bind(other_id)
        .execute(&pool)
        .await
        .unwrap();
    let invalid = checked(&state, actor, &path, 3, 1).await;
    assert_eq!(invalid["can_publish"], false);
    assert!(
        invalid["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["node_id"] == saved["id"] && row["field"] == "audio_assets")
    );
    sqlx::query("UPDATE lexicon_next.audio_asset_references SET entry_id=$2 WHERE asset_id=$1")
        .bind(asset)
        .bind(entry_id)
        .execute(&pool)
        .await
        .unwrap();
    let preview = checked(&state, actor, &path, 3, 1).await;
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
    let mut removed = with_audio["draft"].clone();
    removed["senses"][0]["definitions"][0]
        .as_object_mut()
        .unwrap()
        .remove("audio_assets");
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":3,"draft":removed})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM lexicon_next.audio_asset_references WHERE asset_id=$1"
        )
        .bind(asset)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM lexicon_next.publication_audio_references WHERE asset_id=$1"
        )
        .bind(asset)
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
    let storage: Arc<dyn ObjectStore> = MemoryAdapter::object_store(
        StorageSpace::parse("audio").unwrap(),
        StoragePolicy::new(
            StoragePrivacy::Private,
            1024 * 1024,
            Duration::from_secs(60),
            None,
        )
        .unwrap(),
    );
    assert_eq!(
        tsz_rust::lexicon::audio_assets::reclaim_once(&pool, &storage)
            .await
            .unwrap(),
        0
    );
    assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM lexicon.audio_assets WHERE id=$1 AND reclamation_started_at IS NULL)").bind(asset).fetch_one(&pool).await.unwrap());
    // Publication history is a hard retention boundary, including migration rollback.
    assert!(
        sqlx::raw_sql(include_str!(
            "../../migrations/20261116090000_lexicon_next_publications.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
}

#[sqlx::test]
async fn publication_migration_round_trip_preserves_existing_drafts(pool: PgPool) {
    let mut receipt_rollback = pool.begin().await.unwrap();
    sqlx::raw_sql(concat!(
        include_str!("../../migrations/20261220110004_class_dictation_check_ins.down.sql"),
        "\n",
        include_str!("../../migrations/20261220110003_class_skill_practice.down.sql"),
        "\n",
        include_str!("../../migrations/20261220110002_assignment_reports.down.sql"),
        "\n",
        include_str!("../../migrations/20261220110001_class_assignments.down.sql"),
        "\n",
        include_str!("../../migrations/20261220090000_learning_dictation_materials.down.sql"),
        "\n",
        include_str!("../../migrations/20261217120100_dictionary_lookup_surfaces.down.sql"),
        "\n",
        include_str!("../../migrations/20261217120000_dictionary_lookup_feedback.down.sql"),
        "\n",
        include_str!("../../migrations/20261220160000_public_choice_draws.down.sql"),
        "\n",
        include_str!("../../migrations/20261220143000_initial_choice_batches.down.sql"),
        "\n",
        include_str!("../../migrations/20261216110000_choice_preview_catalogue_version.down.sql"),
        "\n",
        include_str!("../../migrations/20261216090000_teaching_review_receipts.down.sql"),
    ))
    .execute(&mut *receipt_rollback)
    .await
    .unwrap();
    receipt_rollback.commit().await.unwrap();
    sqlx::raw_sql(concat!(
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/recognition_support/down.rs"
        )),
        include_str!("../../migrations/20261214060000_private_recommendations.down.sql"),
        "\n",
        include_str!("../../migrations/20261214050000_private_multiselect_reviews.down.sql"),
        "\n",
        include_str!("../../migrations/20261214030000_private_practice.down.sql"),
        "\n",
        include_str!("../../migrations/20261217131100_class_task_question_types.down.sql"),
        "\n",
        include_str!("../../migrations/20261217131000_class_task_daily_count.down.sql"),
        "\n",
        include_str!("../../migrations/20261214020000_class_learning.down.sql"),
        "\n",
        include_str!("../../migrations/20261208104500_multiselect_topic_recall.down.sql"),
        "\n",
        include_str!("../../migrations/20261208103000_multiselect_evidence.down.sql"),
        "\n",
        include_str!("../../migrations/20261207112000_multiselect_review_jobs.down.sql"),
        "\n",
        include_str!("../../migrations/20261207110000_remove_multiselect_contrasts.down.sql"),
        "\n",
        include_str!("../../migrations/20261206150500_structured_gloss_recall.down.sql"),
        "\n",
        include_str!("../../migrations/20261203090000_lexicon_next_consumers.down.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool.clone());
    let initial = create(&state, actor).await;
    sqlx::raw_sql(include_str!(
        "../../migrations/20261126020000_assessed_learning_sources.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261116090000_lexicon_next_publications.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261116090000_lexicon_next_publications.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(concat!(
        include_str!("../../migrations/20261126020000_assessed_learning_sources.up.sql"),
        "\n",
        include_str!("../../migrations/20261206150500_structured_gloss_recall.up.sql"),
        "\n",
        include_str!("../../migrations/20261207110000_remove_multiselect_contrasts.up.sql"),
        "\n",
        include_str!("../../migrations/20261207112000_multiselect_review_jobs.up.sql"),
        "\n",
        include_str!("../../migrations/20261208103000_multiselect_evidence.up.sql"),
        "\n",
        include_str!("../../migrations/20261208104500_multiselect_topic_recall.up.sql"),
        "\n",
        include_str!("../../migrations/20261214020000_class_learning.up.sql"),
        "\n",
        include_str!("../../migrations/20261217131000_class_task_daily_count.up.sql"),
        "\n",
        include_str!("../../migrations/20261217131100_class_task_question_types.up.sql"),
        "\n",
        include_str!("../../migrations/20261203090000_lexicon_next_consumers.up.sql"),
        "\n",
        include_str!("../../migrations/20261214030000_private_practice.up.sql"),
        "\n",
        include_str!("../../migrations/20261214050000_private_multiselect_reviews.up.sql"),
        "\n",
        include_str!("../../migrations/20261214060000_private_recommendations.up.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(concat!(
        include_str!("../../migrations/20261216090000_teaching_review_receipts.up.sql"),
        "\n",
        include_str!("../../migrations/20261216110000_choice_preview_catalogue_version.up.sql"),
        "\n",
        include_str!("../../migrations/20261220143000_initial_choice_batches.up.sql"),
        "\n",
        include_str!("../../migrations/20261220160000_public_choice_draws.up.sql"),
        "\n",
        include_str!("../../migrations/20261217120000_dictionary_lookup_feedback.up.sql"),
        "\n",
        include_str!("../../migrations/20261217120100_dictionary_lookup_surfaces.up.sql"),
        "\n",
        include_str!("../../migrations/20261220090000_learning_dictation_materials.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110001_class_assignments.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110002_assignment_reports.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110003_class_skill_practice.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110004_class_dictation_check_ins.up.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    let receipt_table: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('lexicon_next.teaching_review_receipts')::text")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        receipt_table.as_deref(),
        Some("lexicon_next.teaching_review_receipts")
    );
    let (_, read) = call(
        &state,
        Some(actor),
        "GET",
        &format!("/entries/{}", initial["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(read, initial);
}

#[sqlx::test]
async fn publication_keeps_relation_order_and_repeated_targets(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool);
    let mut targets = Vec::new();
    for _ in 0..2 {
        let (path, target) = fixture(&state, &state.pool, actor).await;
        let preview = checked(&state, actor, &path, 2, 1).await;
        let (status, published) = full_call(
            &state,
            actor,
            "POST",
            &format!("{path}/publications"),
            command(&preview),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{published}");
        targets.push((
            target["id"].clone(),
            target["draft"]["senses"][0]["id"].clone(),
            published["id"].clone(),
        ));
    }
    let (path, source) = fixture(&state, &state.pool, actor).await;
    let mut content = source["draft"].clone();
    let ordered = [(1, "synonym"), (0, "synonym"), (1, "antonym")];
    content["senses"][0]["relations"] = json!(ordered.iter().map(|&(i, kind)| {
        json!({"id":Uuid::now_v7(),"relation":kind,"target_word_id":targets[i].0,"target_sense_id":targets[i].1,"score":"80"})
    }).collect::<Vec<_>>());
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":content}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let preview = checked(&state, actor, &path, 3, 1).await;
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let frozen = published["snapshot"]["relation_targets"]
        .as_array()
        .unwrap();
    assert_eq!(frozen.len(), ordered.len());
    for (row, (index, _)) in frozen.iter().zip(ordered) {
        assert_eq!(
            (&row["entry_id"], &row["sense_id"], &row["publication_id"]),
            (&targets[index].0, &targets[index].1, &targets[index].2)
        );
    }
}

#[sqlx::test]
async fn publication_pins_relation_versions_and_blocks_archiving_live_targets(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (target_path, target) = fixture(&state, &pool, actor).await;
    let preview = checked(&state, actor, &target_path, 2, 1).await;
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{target_path}/publications"),
            command(&preview)
        )
        .await
        .0,
        StatusCode::OK
    );
    let (source_path, source) = fixture(&state, &pool, actor).await;
    let mut content = source["draft"].clone();
    content["senses"][0]["relations"] = json!([{"id":Uuid::now_v7(),"relation":"synonym","target_word_id":target["id"],"target_sense_id":target["draft"]["senses"][0]["id"],"score":"80"}]);
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &source_path,
            json!({"expected_revision":2,"draft":content})
        )
        .await
        .0,
        StatusCode::OK
    );
    let old_preview = checked(&state, actor, &source_path, 3, 1).await;
    let mut changed = target["draft"].clone();
    changed["headword"] = json!("new target");
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &target_path,
            json!({"expected_revision":2,"draft":changed})
        )
        .await
        .0,
        StatusCode::OK
    );
    let preview = checked(&state, actor, &target_path, 3, 2).await;
    let (status, target_published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{target_path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{target_published}");
    assert_eq!(
        full_call(
            &state,
            actor,
            "POST",
            &format!("{source_path}/publications"),
            command(&old_preview)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let preview = checked(&state, actor, &source_path, 3, 1).await;
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{source_path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(
        published["snapshot"]["relation_targets"][0]["publication_id"],
        target_published["id"]
    );
    assert_eq!(
        published["snapshot"]["relation_targets"][0]["headword"],
        "new target"
    );
    assert!(
        published["snapshot"]["relation_targets"][0]["forms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|form| form["locale"] == "en-US" && form["text"] == "center")
    );
    let references = format!("{target_path}/inbound-references");
    let (status, response) = full_call(&state, actor, "GET", &references, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["total"], 1);
    assert_eq!(response["items"][0]["source_id"], source["id"]);
    assert_eq!(response["items"][0]["target_sense_label"], "某物的中心位置");
    assert_eq!(response["items"][0]["in_draft"], true);
    assert_eq!(response["items"][0]["in_publication"], true);
    let (status, past_end) = full_call(
        &state,
        actor,
        "GET",
        &format!("{references}?page=2&page_size=1"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{past_end}");
    assert_eq!(past_end["total"], 1);
    assert_eq!(past_end["items"], json!([]));

    content["senses"][0]["relations"] = json!([]);
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &source_path,
            json!({"expected_revision":3,"draft":content})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, response) = full_call(&state, actor, "GET", &references, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["items"][0]["in_draft"], false);
    assert_eq!(response["items"][0]["in_publication"], true);
    assert_eq!(
        response["items"][0]["target_publication_id"],
        target_published["id"]
    );
    let (same_name_path, _) = fixture(&state, &pool, actor).await;
    let (status, same_name) = full_call(
        &state,
        actor,
        "GET",
        &format!("{same_name_path}/inbound-references"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{same_name}");
    assert_eq!(same_name["total"], 0);
    let (status, error) = full_call(&state, actor, "POST", "/workspace/commands", json!({"request_id":Uuid::now_v7(),"action":"archive","items":[{"entry_id":target["id"],"base_revision":3,"base_lifecycle_revision":3}]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(
        error["detail"]
            .as_str()
            .unwrap()
            .contains("已发布拓展词引用")
    );
    let preview = checked(&state, actor, &source_path, 4, 2).await;
    let (status, saved) = full_call(
        &state,
        actor,
        "POST",
        &format!("{source_path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, empty) = full_call(&state, actor, "GET", &references, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["items"], json!([]));
}

#[sqlx::test]
async fn publication_archive_restore_and_delete_preserve_frozen_history(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let state = AppState::for_test(pool.clone());
    let (path, saved) = fixture(&state, &pool, actor).await;
    let preview = checked(&state, actor, &path, 2, 1).await;
    let (_, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert!(
        sqlx::query("UPDATE lexicon_next.publications SET snapshot=snapshot WHERE entry_id=$1")
            .bind(saved["id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .execute(&pool)
            .await
            .is_err()
    );
    for (action, lifecycle, expected) in [
        ("archive", 2, "archived"),
        ("restore", 3, "published"),
        ("archive", 4, "archived"),
    ] {
        let (status, result) = full_call(&state, actor, "POST", "/workspace/commands", json!({"request_id":Uuid::now_v7(),"action":action,"items":[{"entry_id":saved["id"],"base_revision":2,"base_lifecycle_revision":lifecycle}]})).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let (_, read) = full_call(
            &state,
            actor,
            "GET",
            &format!("{path}/publication"),
            Value::Null,
        )
        .await;
        assert_eq!(read["status"], expected);
        assert_eq!(read["current"], published);
    }
    let (status, error) = full_call(&state, actor, "POST", "/workspace/commands", json!({"request_id":Uuid::now_v7(),"action":"delete","items":[{"entry_id":saved["id"],"base_revision":2,"base_lifecycle_revision":5}]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(error["detail"].as_str().unwrap().contains("发布历史"));
}

#[sqlx::test]
async fn publication_archive_and_restore_check_frozen_targets_as_a_batch(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    for source_first in [false, true] {
        archive_and_restore_pair(&state, &pool, actor, source_first).await;
    }
}

async fn archive_and_restore_pair(
    state: &AppState,
    pool: &PgPool,
    actor: Uuid,
    source_first: bool,
) {
    let mut pair = [
        fixture(state, pool, actor).await,
        fixture(state, pool, actor).await,
    ];
    pair.sort_by(|a, b| a.0.cmp(&b.0));
    if !source_first {
        pair.reverse();
    }
    let [(source_path, source), (target_path, target)] = pair;
    let preview = checked(state, actor, &target_path, 2, 1).await;
    assert_eq!(
        full_call(
            state,
            actor,
            "POST",
            &format!("{target_path}/publications"),
            command(&preview)
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut content = source["draft"].clone();
    content["senses"][0]["relations"] = json!([{"id":Uuid::now_v7(),"relation":"synonym","target_word_id":target["id"],"target_sense_id":target["draft"]["senses"][0]["id"],"score":"80"}]);
    assert_eq!(
        full_call(
            state,
            actor,
            "PUT",
            &source_path,
            json!({"expected_revision":2,"draft":content})
        )
        .await
        .0,
        StatusCode::OK
    );
    let preview = checked(state, actor, &source_path, 3, 1).await;
    assert_eq!(
        full_call(
            state,
            actor,
            "POST",
            &format!("{source_path}/publications"),
            command(&preview)
        )
        .await
        .0,
        StatusCode::OK
    );
    content["senses"][0]["relations"] = json!([]);
    let (status, source) = full_call(
        state,
        actor,
        "PUT",
        &source_path,
        json!({"expected_revision":3,"draft":content}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{source}");
    // Only the frozen publication still links the target. A batch without its
    // source must roll back *both* entries, including the unrelated one.
    let (_, unrelated) = fixture(state, pool, actor).await;
    let blocked = list_command("archive", &[(&target, 2), (&unrelated, 1)]);
    let (status, error) =
        full_call(state, actor, "POST", "/workspace/commands", blocked.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    let recorded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM lexicon_next.list_commands WHERE request_id=$1)",
    )
    .bind(serde_json::from_value::<Uuid>(blocked["request_id"].clone()).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!recorded);
    let (_, unchanged) = full_call(
        state,
        actor,
        "GET",
        &format!("/workspace/entries/{}", unrelated["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(unchanged["status"], "draft");
    assert_eq!(unchanged["lifecycle_revision"], 1);
    let mut batch = list_command("archive", &[(&source, 2), (&target, 2)]);
    let (status, result) =
        full_call(state, actor, "POST", "/workspace/commands", batch.clone()).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    batch["items"].as_array_mut().unwrap().reverse();
    assert_eq!(
        full_call(state, actor, "POST", "/workspace/commands", batch).await,
        (status, result)
    );
    let restore = list_command("restore", &[(&source, 3)]);
    let (status, result) = full_call(state, actor, "POST", "/workspace/commands", restore).await;
    assert_eq!(status, StatusCode::CONFLICT, "{result}");
    let (_, read) = full_call(
        state,
        actor,
        "GET",
        &format!("{source_path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(read["status"], "archived");
    assert_eq!(read["lifecycle_revision"], 3);
    let restore_both = list_command("restore", &[(&source, 3), (&target, 3)]);
    let (status, result) =
        full_call(state, actor, "POST", "/workspace/commands", restore_both).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, read) = full_call(
        state,
        actor,
        "GET",
        &format!("{source_path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(read["status"], "published");
}

#[sqlx::test]
async fn phrase_can_save_publish_and_reload_with_catalog_grammar(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (status, entry) = full_call(
        &state,
        actor,
        "POST",
        "/entries",
        json!({
            "target_language":"en","medium_locale":"zh-Hans","kind":"phrase","headword":"take off"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{entry}");
    let path = format!("/entries/{}", entry["id"].as_str().unwrap());
    let part = Uuid::now_v7();
    sqlx::query("INSERT INTO catalog.parts_of_speech(id,code,kind,name_zh,name_en,abbreviation,short_name_zh,full_name_en) VALUES($1,'phrase_verbal_constituent','phrase','动词性成分','Verbal constituent','V','动词性成分','Verbal constituent')").bind(part).execute(&pool).await.unwrap();
    let sub = "PHRASE_INTRANSITIVE";
    sqlx::query("INSERT INTO catalog.sub_parts_of_speech(id,part_of_speech_id,code,name_zh,name_en,short_name_zh,abbreviation,full_name_en) VALUES($1,$2,$3,'不及物动副短语','Intransitive verbal phrase','不及物短语','V-I','Intransitive verbal phrase')").bind(Uuid::now_v7()).bind(part).bind(sub).execute(&pool).await.unwrap();
    let group = Uuid::now_v7();
    let grammar = Uuid::now_v7();
    let mut editor = form_editor();
    editor["pos"][0]["pos"] = json!("phrase_verbal_constituent");
    for region in ["uk", "us"] {
        editor["contents"][0]["regional_variants"][region]["spelling"] = json!("take off");
    }
    let draft = json!({"schema_version":1,"headword":"take off","forms":[],"form_editor":editor,
        "sense_groups":[{"id":group,"name_zh":"起飞","name_en":"flight"}],
        "grammar_structures":[{"id":grammar,"part_of_speech":"phrase_verbal_constituent","sub_pos":sub,"variants":[{"id":Uuid::now_v7(),"locale":"en","content":{"version":2,"text":"The plane takes off.","annotations":[]}}]}],
        "senses":[{"id":Uuid::now_v7(),"part_of_speech":"phrase_verbal_constituent","sub_pos":sub,"level":"A1","sense_group_id":group,
            "definitions":[{"id":Uuid::now_v7(),"locale":"en","text":"to begin flying","style":"definition","level":"A1","grammar_structure_id":grammar},{"id":Uuid::now_v7(),"locale":"zh-Hans","text":"起飞","style":"definition","level":"A1","grammar_structure_id":grammar}],
            "equivalents":[{"id":Uuid::now_v7(),"locale":"zh-Hans","text":"起飞"}]}]});
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":1,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut invalid = draft.clone();
    invalid["senses"][0]["part_of_speech"] = json!("phrase_unknown");
    let (status, _) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":invalid}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let preview = checked(&state, actor, &path, 2, 1).await;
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
    let (_, publication_state) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(publication_state["status"], "published");
    assert_eq!(
        publication_state["current"]["snapshot"]["draft"]["senses"][0]["part_of_speech"],
        "phrase_verbal_constituent"
    );
    let (status, page) = full_call(
        &state,
        actor,
        "GET",
        "/workspace/entries?pos=phrase_verbal_constituent&kind=phrase&level=A1",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["items"][0]["levels"], json!(["A1"]));
    let (_, legacy) = call(
        &state,
        Some(actor),
        "GET",
        "/workspace/entries",
        Value::Null,
    )
    .await;
    assert!(legacy["items"][0].get("levels").is_none());
}

async fn dialect_save(
    state: &AppState,
    actor: Uuid,
    path: &str,
    entry: &Value,
    usage: &str,
    target: Option<&Value>,
) -> (StatusCode, Value) {
    let old = &entry["dialect_senses"][0]["target"];
    let target=target.map(|v|json!({"entry_id":v["id"],"revision":v["revision"],"sense_id":v["draft"]["senses"][0]["id"]}));
    full_call(state,actor,"PUT",path,json!({"expected_revision":entry["revision"],"draft":entry["draft"],"dialect_changes":[{"sense_id":entry["draft"]["senses"][0]["id"],"usage":usage,"target":target,"previous_target_revision":old["revision"]}]})).await
}
async fn publish_dialect(
    state: &AppState,
    actor: Uuid,
    path: &str,
    revision: i64,
    lifecycle: i64,
) -> Value {
    let p = checked(state, actor, path, revision, lifecycle).await;
    assert_eq!(p["can_publish"], true, "{p}");
    let (status, rec) = full_call(
        state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&p),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rec}");
    p
}
#[sqlx::test]
async fn dialect_pairs_publish_independently_and_never_resolve_a_draft(pool: PgPool) {
    let down = include_str!("../../migrations/20261116160000_lexicon_next_dialect_pairs.down.sql");
    sqlx::raw_sql(down).execute(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261116160000_lexicon_next_dialect_pairs.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (brit, a) = fixture(&state, &pool, actor).await;
    let (amer, b) = fixture(&state, &pool, actor).await;
    let (ok, b) = dialect_save(&state, actor, &amer, &b, "en-US", None).await;
    assert_eq!(ok, StatusCode::OK, "{b}");
    let (ok, a) = dialect_save(&state, actor, &brit, &a, "en-GB", Some(&b)).await;
    assert_eq!(ok, StatusCode::OK, "{a}");
    let (_, b) = full_call(&state, actor, "GET", &amer, Value::Null).await;
    assert_eq!(
        a["dialect_senses"][0]["target"]["sense_id"],
        b["draft"]["senses"][0]["id"]
    );
    assert_eq!(
        b["dialect_senses"][0]["target"]["sense_id"],
        a["draft"]["senses"][0]["id"]
    );
    let read = format!("{brit}/publication");
    let p = publish_dialect(&state, actor, &brit, 3, 1).await;
    assert!(
        p["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["field"] == "dialect_pairs")
    );
    let (_, first) = full_call(&state, actor, "GET", &read, Value::Null).await;
    assert_eq!(first["dialect_senses"][0]["paired"], true);
    assert!(first["dialect_senses"][0]["target"].is_null());
    publish_dialect(&state, actor, &amer, 4, 1).await;
    let (_, live) = full_call(&state, actor, "GET", &read, Value::Null).await;
    assert_eq!(live["dialect_senses"][0]["target"]["headword"], "center");
    assert_eq!(live["current"], first["current"]);
    let (status, links) = full_call(
        &state,
        actor,
        "GET",
        &format!("{brit}/inbound-references"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{links}");
    assert_eq!(links["total"], 1);
    assert_eq!(links["items"][0]["kind"], "dialect_pair");
    assert_eq!(links["items"][0]["source_id"], b["id"]);
    assert_eq!(links["items"][0]["in_draft"], true);
    assert_eq!(links["items"][0]["in_publication"], true);

    for (action, lifecycle) in [("archive", 2), ("restore", 3)] {
        let (ok,out)=full_call(&state,actor,"POST","/workspace/commands",json!({"action":action,"request_id":Uuid::now_v7(),"items":[{"entry_id":b["id"],"base_revision":4,"base_lifecycle_revision":lifecycle}]})).await;
        assert_eq!(ok, StatusCode::OK, "{out}");
        assert_eq!(full_call(&state,actor,"GET",&read,Value::Null).await.1["dialect_senses"][0]["target"].is_null(),action=="archive");
    }
    // Old-client save: no pair field/command. It cannot erase the reciprocal edge.
    let (ok, legacy) = full_call(
        &state,
        actor,
        "PUT",
        &format!("{brit}?legacy"),
        json!({"expected_revision":3,"draft":a["draft"]}),
    )
    .await;
    assert_eq!(ok, StatusCode::OK);
    assert!(legacy.get("dialect_senses").is_none());
    let (_, a) = full_call(&state, actor, "GET", &brit, Value::Null).await;
    assert_eq!(a["dialect_senses"][0]["target"]["entry_id"], b["id"]);
    let (ok, a) = dialect_save(&state, actor, &brit, &a, "en-GB", None).await;
    assert_eq!(ok, StatusCode::OK, "{a}");
    assert_eq!(
        full_call(&state, actor, "GET", &read, Value::Null).await.1["dialect_senses"],
        live["dialect_senses"]
    );
    let mut draft = a["draft"].clone();
    let definition = draft["senses"][0]["definitions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|item| item["locale"] == "zh-Hans")
        .unwrap();
    definition["text"] = json!("尚未发布的解释");
    let (status, changed) = full_call(
        &state,
        actor,
        "PUT",
        &brit,
        json!({"expected_revision":5,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let (status, links) = full_call(
        &state,
        actor,
        "GET",
        &format!("{brit}/inbound-references"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{links}");
    assert_eq!(links["items"][0]["in_draft"], false);
    assert_eq!(links["items"][0]["in_publication"], true);
    assert_eq!(links["items"][0]["target_sense_label"], "某物的中心位置");
    assert_eq!(
        links["items"][0]["target_publication_id"],
        first["current"]["id"]
    );
    publish_dialect(&state, actor, &brit, 6, 2).await;
    let (_, other) = full_call(
        &state,
        actor,
        "GET",
        &format!("{amer}/publication"),
        Value::Null,
    )
    .await;
    assert!(other["dialect_senses"][0]["target"].is_null());
    assert_eq!(
        full_call(&state, actor, "GET", &amer, Value::Null).await.1["dialect_senses"][0]["paired"],
        false
    );
    assert!(sqlx::raw_sql(down).execute(&pool).await.is_err());
}

#[sqlx::test]
async fn dialect_pairs_conflict_and_permissions_leave_both_sides_intact(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let stranger = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (target, b) = fixture(&state, &pool, actor).await;
    let (ok, b) = dialect_save(&state, actor, &target, &b, "en-US", None).await;
    assert_eq!(ok, StatusCode::OK);
    let (left, a) = fixture(&state, &pool, actor).await;
    let (right, c) = fixture(&state, &pool, actor).await;
    let (foreign, f) = fixture(&state, &pool, stranger).await;
    assert_eq!(
        dialect_save(&state, stranger, &foreign, &f, "en-GB", Some(&b))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        dialect_save(&state, actor, &left, &a, "en-US", Some(&b))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (one, two) = tokio::join!(
        dialect_save(&state, actor, &left, &a, "en-GB", Some(&b)),
        dialect_save(&state, actor, &right, &c, "en-GB", Some(&b))
    );
    assert!(
        matches!(
            (one.0, two.0),
            (StatusCode::OK, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::OK)
        ),
        "{one:?} {two:?}"
    );
    let (winner, loser) = if one.0 == StatusCode::OK {
        (&left, &right)
    } else {
        (&right, &left)
    };
    let (_, w) = full_call(&state, actor, "GET", winner, Value::Null).await;
    let (_, l) = full_call(&state, actor, "GET", loser, Value::Null).await;
    assert_eq!(l["revision"], 2);
    let (_, b) = full_call(&state, actor, "GET", &target, Value::Null).await;
    assert_eq!(b["dialect_senses"][0]["target"]["entry_id"], w["id"]);
    assert_eq!(
        dialect_save(&state, actor, winner, &w, "en-GB", Some(&l))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        full_call(&state, actor, "GET", &target, Value::Null)
            .await
            .1,
        b
    );
    let (status, l) = dialect_save(&state, actor, loser, &l, "en-US", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, b_updated) = full_call(
        &state,
        actor,
        "PUT",
        &target,
        json!({"expected_revision":b["revision"],"draft":b["draft"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The source is unchanged, but unlinking would overwrite an unseen peer version.
    assert_eq!(
        dialect_save(&state, actor, winner, &w, "en-GB", Some(&l))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (_, w) = full_call(&state, actor, "GET", winner, Value::Null).await;
    assert_eq!(
        w["dialect_senses"][0]["target"]["revision"],
        b_updated["revision"]
    );
    let (status, replaced) = dialect_save(&state, actor, winner, &w, "en-GB", Some(&l)).await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    let (_, previous) = full_call(&state, actor, "GET", &target, Value::Null).await;
    assert_eq!(previous["dialect_senses"][0]["paired"], false);
    assert_eq!(previous["dialect_senses"][0]["no_equivalent"], false);
    let (_, new_peer) = full_call(&state, actor, "GET", loser, Value::Null).await;
    assert_eq!(new_peer["dialect_senses"][0]["target"]["entry_id"], w["id"]);
    let (status,none)=full_call(&state,actor,"PUT",&target,json!({"expected_revision":previous["revision"],"draft":previous["draft"],"dialect_changes":[{"sense_id":previous["draft"]["senses"][0]["id"],"usage":"en-US","no_equivalent":true,"note":"已人工核对"}]})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(none["dialect_senses"][0]["note"], "已人工核对");
}

#[sqlx::test]
async fn dialect_pair_reapplying_same_target_preserves_identity_and_peer_revision(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (source_path, source) = fixture(&state, &pool, actor).await;
    let (peer_path, peer) = fixture(&state, &pool, actor).await;

    let (status, peer) = dialect_save(&state, actor, &peer_path, &peer, "en-US", None).await;
    assert_eq!(status, StatusCode::OK, "{peer}");
    let (status, source) =
        dialect_save(&state, actor, &source_path, &source, "en-GB", Some(&peer)).await;
    assert_eq!(status, StatusCode::OK, "{source}");

    let source_id: Uuid = serde_json::from_value(source["id"].clone()).unwrap();
    let (_, peer_after_pair) = full_call(&state, actor, "GET", &peer_path, Value::Null).await;
    let pair_id_before: Uuid = sqlx::query_scalar(
        "SELECT (item->>'pair_id')::uuid FROM lexicon_next.draft_revisions r, jsonb_array_elements(r.dialect_senses) item WHERE r.entry_id=$1 AND r.revision=$2",
    )
    .bind(source_id)
    .bind(source["revision"].as_i64().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    let pair_count_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lexicon_next.dialect_pairs")
            .fetch_one(&pool)
            .await
            .unwrap();

    let (status, repeated) = dialect_save(
        &state,
        actor,
        &source_path,
        &source,
        "en-GB",
        Some(&peer_after_pair),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repeated}");

    let (_, peer_after_repeat) = full_call(&state, actor, "GET", &peer_path, Value::Null).await;
    assert_eq!(peer_after_repeat["revision"], peer_after_pair["revision"]);
    let pair_id_after: Uuid = sqlx::query_scalar(
        "SELECT (item->>'pair_id')::uuid FROM lexicon_next.draft_revisions r, jsonb_array_elements(r.dialect_senses) item WHERE r.entry_id=$1 AND r.revision=$2",
    )
    .bind(source_id)
    .bind(repeated["revision"].as_i64().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pair_id_after, pair_id_before);
    let pair_count_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lexicon_next.dialect_pairs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(pair_count_after, pair_count_before);
}

#[sqlx::test]
async fn dialect_projects_distinct_senses_from_one_peer_revision(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (source, a) = fixture(&state, &pool, actor).await;
    let (peer, b) = fixture(&state, &pool, actor).await;
    let mut docs = [a["draft"].clone(), b["draft"].clone()];
    for doc in &mut docs {
        let second = json!({"id":Uuid::now_v7(),"part_of_speech":"noun","definitions":[],"equivalents":[{"id":Uuid::now_v7(),"locale":"zh-Hans","text":"第二义"}]});
        doc["senses"].as_array_mut().unwrap().push(second);
    }
    let targets: Vec<_> = docs[1]["senses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| json!({"sense_id":s["id"],"usage":"en-US"}))
        .collect();
    let (ok, b) = full_call(
        &state,
        actor,
        "PUT",
        &peer,
        json!({"expected_revision":b["revision"],"draft":docs[1],"dialect_changes":targets}),
    )
    .await;
    assert_eq!(ok, StatusCode::OK, "{b}");
    let links:Vec<_>=docs[0]["senses"].as_array().unwrap().iter().zip(targets).map(|(s,t)|json!({"sense_id":s["id"],"usage":"en-GB","target":{"entry_id":b["id"],"sense_id":t["sense_id"],"revision":b["revision"]}})).collect();
    let (ok, result) = full_call(
        &state,
        actor,
        "PUT",
        &source,
        json!({"expected_revision":a["revision"],"draft":docs[0],"dialect_changes":links}),
    )
    .await;
    assert_eq!(ok, StatusCode::OK, "{result}");
    for (i, link) in links.iter().enumerate() {
        let row = result["dialect_senses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["sense_id"] == link["sense_id"])
            .unwrap();
        assert_eq!(row["target"]["sense_id"], link["target"]["sense_id"]);
        assert_eq!(row["target"]["revision"], 4);
        assert_eq!(
            row["target"]["gloss"],
            if i == 0 { "中心" } else { "第二义" }
        );
    }
}

#[sqlx::test]
async fn form_question_eligibility_survives_legacy_writes_and_freezes_at_publication(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    sqlx::query("UPDATE catalog.form_types SET default_question_eligible=false WHERE code='base'")
        .execute(&pool)
        .await
        .unwrap();
    let state = AppState::for_test(pool.clone());
    let (path, saved) = fixture(&state, &pool, actor).await;
    let form_id = &saved["draft"]["form_editor"]["pos"][0]["forms"][0]["id"];
    let disabled = json!([{"form_id": form_id, "eligible": false}]);
    assert_eq!(saved["draft"]["form_question_eligibility"], disabled);
    sqlx::query("UPDATE catalog.form_types SET default_question_eligible=true WHERE code='base'")
        .execute(&pool)
        .await
        .unwrap();
    let legacy_path = format!("{path}?legacy-questions");
    let (status, legacy) = full_call(&state, actor, "GET", &legacy_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(legacy["draft"].get("form_question_eligibility").is_none());
    let (status, saved_legacy) = full_call(
        &state,
        actor,
        "PUT",
        &legacy_path,
        json!({"expected_revision":saved["revision"],"draft":legacy["draft"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_legacy}");
    let (status, edited) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edited["draft"]["form_question_eligibility"], disabled);
    let preview = checked(
        &state,
        actor,
        &path,
        edited["revision"].as_i64().unwrap(),
        1,
    )
    .await;
    let (status, published) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(
        published["snapshot"]["draft"]["form_question_eligibility"],
        disabled
    );
    let mut draft = edited["draft"].clone();
    draft["form_question_eligibility"][0]["form_id"] = json!(Uuid::now_v7());
    assert_eq!(
        full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":edited["revision"],"draft":draft})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    draft["form_question_eligibility"] = json!([{"form_id":form_id,"eligible":true}]);
    let (status, enabled) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":edited["revision"],"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    assert!(enabled["draft"].get("form_question_eligibility").is_none());
    let (_, current) = full_call(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    assert_eq!(
        current["current"]["snapshot"]["draft"]["form_question_eligibility"],
        disabled
    );
}

#[sqlx::test]
async fn publication_limits_distinct_choice_definitions(pool: PgPool) {
    let author = admin(&pool, PUBLISH).await;
    let legacy_reviewer = admin(&pool, &["words.access", "words.review_assessment"]).await;
    let state = AppState::for_test(pool.clone());
    for overlapping in [true, false] {
        let (path, saved) = fixture(&state, &pool, author).await;
        let mut draft = saved["draft"].clone();
        let sense = &mut draft["senses"][0];
        let definitions = sense["definitions"].as_array_mut().unwrap();
        definitions.retain(|row| row["locale"] != "zh-Hans");
        let mut equivalents = Vec::new();
        let definition_count = if overlapping { 101 } else { 51 };
        for i in 0..definition_count {
            let text = format!("中文释义{i}");
            definitions.push(
                json!({"id":Uuid::now_v7(),"locale":"zh-Hans","style":"definition",
                "level":"A1","grammar_unbound":true,"text":text}),
            );
            let equivalent = if overlapping {
                text
            } else {
                format!("其他译词{i}")
            };
            equivalents.push(json!({"id":Uuid::now_v7(),"locale":"zh-Hans","text":equivalent}));
        }
        sense["equivalents"] = json!(equivalents);
        let (s, edited) = full_call(
            &state,
            author,
            "PUT",
            &path,
            json!({"expected_revision":saved["revision"],"draft":draft}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{edited}");
        let preview = checked(
            &state,
            author,
            &path,
            edited["revision"].as_i64().unwrap(),
            1,
        )
        .await;
        let publish_url = format!("{path}/publications");
        let input = command(&preview);
        let (s, published) = full_call(&state, author, "POST", &publish_url, input.clone()).await;
        assert_eq!(s, StatusCode::OK, "{published}");
        let publication: Uuid = published["id"].as_str().unwrap().parse().unwrap();
        let count = || {
            sqlx::query_scalar::<_, i64>("SELECT count(DISTINCT definition_id) FROM learning_source.next_choice_candidates WHERE publication_id=$1")
            .bind(publication).fetch_one(&pool)
        };
        assert_eq!(
            count().await.unwrap(),
            if overlapping { definition_count } else { 0 }
        );
        let (status, replayed) = full_call(&state, author, "POST", &publish_url, input).await;
        assert_eq!(status, StatusCode::OK, "{replayed}");
        assert_eq!(replayed, published);
        assert_eq!(
            count().await.unwrap(),
            if overlapping { definition_count } else { 0 }
        );
        if overlapping {
            // Legacy clients can still repair an index created by an older algorithm.
            sqlx::query(
                "DELETE FROM learning_source.next_choice_candidates WHERE publication_id=$1",
            )
            .bind(publication)
            .execute(&pool)
            .await
            .unwrap();
            let assessment = format!("{path}/assessment");
            let (status, current) =
                full_call(&state, legacy_reviewer, "GET", &assessment, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{current}");
            let (status, repaired) = full_call(
                &state, legacy_reviewer, "PUT", &assessment,
                json!({
                    "publication_id": published["id"], "lifecycle_revision": published["lifecycle_revision"],
                    "expected_version": current["version"], "approved": true
                }),
            ).await;
            assert_eq!(status, StatusCode::OK, "{repaired}");
            assert_eq!(repaired, current);
            assert_eq!(count().await.unwrap(), definition_count);
        }
    }
}

#[sqlx::test]
async fn dictionary_and_wordlists_use_frozen_next_publications(pool: PgPool) {
    use crate::account_deletion_support::{call as student_call, setup_bound};
    let (state, student) = setup_bound(&pool).await;
    let actor = admin(&pool, PUBLISH).await;
    let (path, saved) = fixture(&state, &pool, actor).await;
    let id = saved["id"].as_str().unwrap();
    let detail = format!("/api/v1/dictionary/entries/{id}");
    let old = crate::wordlists_support::full_entry(&pool, "centre").await;
    for missing in [&detail, &format!("/api/v1/dictionary/entries/{old}")] {
        assert_eq!(
            student_call(&state, &student, "GET", missing, Value::Null)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    let preview = checked(&state, actor, &path, 2, 1).await;
    let (status, publication) = full_call(
        &state,
        actor,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{publication}");
    let (status, found) = student_call(
        &state,
        &student,
        "GET",
        "/api/v1/dictionary?q=centre",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["pagination"]["total"], 1, "{found}");
    assert_eq!(found["items"][0]["content"]["entry_id"], saved["id"]);
    let (status, entry) = student_call(&state, &student, "GET", &detail, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{entry}");
    assert_eq!(entry["content"]["publication_id"], publication["id"]);
    let mut draft = saved["draft"].clone();
    draft["headword"] = json!("unsaved-to-dictionary");
    let (status, update) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{update}");
    let (status, reread) = student_call(&state, &student, "GET", &detail, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reread, entry);
    let (_, hidden) = student_call(
        &state,
        &student,
        "GET",
        "/api/v1/dictionary?q=unsaved-to-dictionary",
        Value::Null,
    )
    .await;
    assert_eq!(hidden["pagination"]["total"], 0);
    let (_, suggest) = student_call(
        &state,
        &student,
        "GET",
        "/api/v1/wordlists/suggestions?q=centre",
        Value::Null,
    )
    .await;
    assert_eq!(suggest["items"][0]["publication_id"], publication["id"]);
    let (status, rejection) = student_call(
        &state,
        &student,
        "POST",
        "/api/v1/me/wordlists",
        crate::wordlists_support::create_body(&[old]),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejection}");
    assert!(
        rejection["detail"].as_str().unwrap().contains("新版词库"),
        "{rejection}"
    );
}

#[sqlx::test]
async fn published_entry_enters_student_wordlist_until_archived(pool: PgPool) {
    use crate::{
        account_deletion_support::call as student_call, learning_tasks_support as learning,
        wordlists_support as lists,
    };
    let (state, auth) = crate::account_deletion_support::setup_bound(&pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(auth.subject)
    .execute(&pool)
    .await
    .unwrap();
    let author = admin(&pool, PUBLISH).await;
    let (path, saved) = fixture(&state, &pool, author).await;
    let entry: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    let search = "/api/v1/wordlists/suggestions?q=centre";
    let pre = student_call(&state, &auth, "GET", search, Value::Null).await;
    assert_eq!(pre.0, 200, "{}", pre.1);
    assert_eq!(pre.1["items"], json!([]));
    let preview = checked(&state, author, &path, 2, 1).await;
    let (status, p) = full_call(
        &state,
        author,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p}");
    let found = student_call(&state, &auth, "GET", search, Value::Null).await;
    assert_eq!(found.0, StatusCode::OK, "{}", found.1);
    assert_eq!(found.1["items"][0]["publication_id"], p["id"]);
    let assessment = format!("{path}/assessment");
    let (status, compatibility) = full_call(&state, author, "GET", &assessment, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{compatibility}");
    assert_eq!(compatibility["publication_id"], p["id"]);
    assert_eq!(compatibility["approved"], true);
    let old_reviewer = admin(&pool, &["words.access", "words.review_assessment"]).await;
    let (status, error) = full_call(
        &state,
        old_reviewer,
        "PUT",
        &assessment,
        json!({
            "publication_id": p["id"], "lifecycle_revision": p["lifecycle_revision"],
            "expected_version": compatibility["version"], "approved": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    let idx: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM learning_source.next_choice_candidates WHERE entry_id=$1",
    )
    .bind(entry)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(idx > 0);
    assert_eq!(found.1["items"][0]["entry_id"], saved["id"]);
    let typo = student_call(
        &state,
        &auth,
        "GET",
        "/api/v1/wordlists/suggestions?q=centtre",
        Value::Null,
    )
    .await;
    assert_eq!(typo.1["items"][0]["entry_id"], saved["id"], "{}", typo.1);

    let (s, list) = student_call(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        lists::create_body(&[entry]),
    )
    .await;
    assert_eq!(s, 200, "{list}");
    let id: Uuid = serde_json::from_value(list["id"].clone()).unwrap();
    let (_, rows) = student_call(
        &state,
        &auth,
        "GET",
        &format!("/api/v1/me/wordlists/{id}/items?view=full"),
        Value::Null,
    )
    .await;
    assert_eq!(rows["items"].as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows["items"][0]["entry"]["publication_id"], p["id"]);
    let task = learning::create(&state, &auth, id, "longterm").await;
    let run = learning::start(&state, &auth, &task).await;
    let questions = learning::questions(&state, &auth, &run).await;
    let new = questions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["prompt"]["definition"] == "某物的中心位置")
        .expect("published source is included");
    let (status, receipt) = full_call(
        &state,
        old_reviewer,
        "POST",
        &format!("{path}/teaching-review-receipts"),
        teaching_review_input(&p),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let (_, after_review) = full_call(&state, author, "GET", &assessment, Value::Null).await;
    assert_eq!(after_review, compatibility);
    let (status, legacy_replay) = full_call(
        &state,
        old_reviewer,
        "PUT",
        &assessment,
        json!({
            "publication_id":p["id"],
            "lifecycle_revision":p["lifecycle_revision"],
            "expected_version":compatibility["version"],
            "approved":true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy_replay}");
    assert_eq!(legacy_replay, compatibility);
    let old_review_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_source.reviews WHERE entry_id=$1")
            .bind(entry)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old_review_count, 0);
    assert_eq!(learning::questions(&state, &auth, &run).await, questions);
    let (s, answer) = student_call(
        &state,
        &auth,
        "POST",
        &learning::answer_path(&run),
        learning::answer_body(new, "centre"),
    )
    .await;
    assert_eq!(s, 200, "{answer}");
    assert_eq!(answer["is_correct"], true);
    let (status, archived) = full_call(
        &state,
        author,
        "POST",
        "/workspace/commands",
        list_command("archive", &[(&saved, 2)]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(
        student_call(&state, &auth, "GET", search, Value::Null)
            .await
            .1["items"],
        json!([])
    );
    let (_, rows) = student_call(
        &state,
        &auth,
        "GET",
        &format!("/api/v1/me/wordlists/{id}/items"),
        Value::Null,
    )
    .await;
    assert!(rows["items"][0]["entry"].is_null());
    let fresh = learning::create(&state, &auth, id, "longterm").await;
    let (status, failure) = student_call(
        &state,
        &auth,
        "POST",
        &format!(
            "/api/v1/me/learning-tasks/{}/runs",
            fresh["id"].as_str().unwrap()
        ),
        learning::start_body(None),
    )
    .await;
    assert!(status.is_client_error(), "{status} {failure}");
    let history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM learning_answers WHERE question_id=$1 AND is_correct",
    )
    .bind(new["id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(history, 1);
    let (status, restored) = full_call(
        &state,
        author,
        "POST",
        "/workspace/commands",
        list_command("restore", &[(&saved, 3)]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    let found = student_call(&state, &auth, "GET", search, Value::Null).await;
    assert_eq!(found.1["items"][0]["publication_id"], p["id"]);
}

#[sqlx::test]
async fn existing_published_entries_are_backfilled_without_review(pool: PgPool) {
    use crate::account_deletion_support::{call as student_call, setup_bound};
    let (state, student) = setup_bound(&pool).await;
    let author = admin(&pool, PUBLISH).await;
    let (path, saved) = fixture(&state, &pool, author).await;
    let preview = checked(&state, author, &path, 2, 1).await;
    let (status, publication) = full_call(
        &state,
        author,
        "POST",
        &format!("{path}/publications"),
        command(&preview),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{publication}");
    let entry: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    let publication_id: Uuid = serde_json::from_value(publication["id"].clone()).unwrap();
    // A publication made before the change may have no student projection at all.
    sqlx::query("DELETE FROM learning_source.reviewed_publications WHERE id=$1")
        .bind(publication_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM learning_source.identities WHERE next_id=$1")
        .bind(entry)
        .execute(&pool)
        .await
        .unwrap();

    let search = "/api/v1/wordlists/suggestions?q=centre";
    let (_, missing) = student_call(&state, &student, "GET", search, Value::Null).await;
    assert_eq!(missing["items"], json!([]));

    for _ in 0..2 {
        tsz_rust::lexicon_next::backfill_learning_publications(&pool)
            .await
            .unwrap();
        let (status, found) = student_call(&state, &student, "GET", search, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["items"][0]["publication_id"], publication["id"]);
        let decisions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM learning_source.reviews WHERE entry_id=$1")
                .bind(entry)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(decisions, 0);
    }
    let (status, rows) = student_call(
        &state,
        &student,
        "POST",
        "/api/v1/me/wordlists",
        crate::wordlists_support::create_body(&[entry]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rows}");
}

#[sqlx::test]
async fn republish_applies_form_eligibility_and_keeps_closed_forms_readable(pool: PgPool) {
    use crate::account_deletion_support::{call as student_call, setup_bound};
    let (state, student) = setup_bound(&pool).await;
    let author = admin(&pool, PUBLISH).await;
    let (path, saved) = fixture(&state, &pool, author).await;
    let publish_url = format!("{path}/publications");
    let preview = checked(&state, author, &path, 2, 1).await;
    let (status, first) = full_call(&state, author, "POST", &publish_url, command(&preview)).await;
    assert_eq!(status, StatusCode::OK);
    let mut draft = saved["draft"].clone();
    let form = draft["form_editor"]["pos"][0]["forms"][0]["id"].clone();
    draft["form_question_eligibility"] = json!([{"form_id":form,"eligible":false}]);
    let (status, updated) = full_call(
        &state,
        author,
        "PUT",
        &path,
        json!({"expected_revision":2,"draft":draft}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let preview = checked(&state, author, &path, 3, 2).await;
    assert_ne!(updated["revision"], first["revision"]);
    let (status, second) = full_call(&state, author, "POST", &publish_url, command(&preview)).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let matches = student_call(
        &state,
        &student,
        "POST",
        "/api/v1/wordlists/import-matches",
        json!({"words":["centre","center"]}),
    )
    .await;
    assert_eq!(matches.0, 200, "{}", matches.1);
    for row in matches.1["items"].as_array().unwrap() {
        assert_eq!(row["status"], "matched");
        assert_eq!(row["candidates"][0]["publication_id"], second["id"]);
        assert!(row["candidates"][0].get("source_library").is_none());
    }
    let available: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM learning_source.choice_candidates WHERE entry_id=$1",
    )
    .bind(saved["id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(available, 0);
    assert!(
        sqlx::raw_sql(include_str!(
            "../../migrations/20261126020000_assessed_learning_sources.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::raw_sql(include_str!(
            "../../migrations/20261126010000_form_question_eligibility.down.sql"
        ))
        .execute(&pool)
        .await
        .is_err()
    );
}

#[sqlx::test]
async fn rich_text_repair_appends_audited_revision_and_preserves_publication(pool: PgPool) {
    use tsz_rust::lexicon::rich_text_repair_scan::{apply, dry_run};

    let actor = admin(&pool, PUBLISH).await;
    let maintenance = admin(&pool, &[]).await;
    let state = AppState::for_test(pool.clone());
    let (path, saved) = fixture(&state, &pool, actor).await;
    let id: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    let taxonomy = equivalent_taxonomy(&pool, "domains", "repair").await;
    let retained = definition_recording(&pool, actor, "en-GB").await;
    let mut draft = saved["draft"].clone();
    let uk = "/form_editor/contents/0/regional_variants/uk";
    draft.pointer_mut(uk).unwrap()["pronunciations"][0]["audio_assets"] = json!([retained]);
    draft["senses"][0]["equivalents"][0]["metadata"] =
        json!({"register_ids":[],"domain_ids":[taxonomy],"commonness":[]});
    let (status, saved) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({
            "expected_revision":2,"draft":draft, "dialect_changes":[{
                "sense_id":draft["senses"][0]["id"], "usage":"en-GB", "no_equivalent":true,
                "note":"已核实"
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let removed = definition_recording(&pool, actor, "en-GB").await;
    let speech = json!({"content":{"version":2,"text":"centre","annotations":[]},"voice_profile":{"voices":[{
        "voice_id":"legacy","enabled":false,"rate_percent":0,"version_id":Uuid::now_v7(),
        "version_name":"legacy","locale":"en-GB","audio_asset_id":removed["id"]
    }]}});
    sqlx::query("UPDATE lexicon_next.draft_revisions SET document=jsonb_set(document,'{form_editor,contents,0,regional_variants,uk,spelling_speech}',$2) WHERE entry_id=$1 AND revision=3")
        .bind(id).bind(speech).execute(&pool).await.unwrap();
    let removed_id: Uuid = serde_json::from_value(removed["id"].clone()).unwrap();
    sqlx::query("INSERT INTO lexicon_next.audio_asset_references(entry_id,asset_id) VALUES($1,$2)")
        .bind(id)
        .bind(removed_id)
        .execute(&pool)
        .await
        .unwrap();
    let preview = checked(&state, actor, &path, 3, 1).await;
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

    // Current publish validation rejects stale speech. Simulate a previously published
    // revision by changing just this stored field after the real publication has frozen it.
    let old: Value = sqlx::query_scalar(
        "UPDATE lexicon_next.draft_revisions SET document=jsonb_set(document,'{form_editor,contents,0,regional_variants,uk,spelling_speech,content,text}',to_jsonb('wrong'::text)) WHERE entry_id=$1 AND revision=3 RETURNING document"
    ).bind(id).fetch_one(&pool).await.unwrap();
    let scope = format!("{path}/publication");
    let (_, before) = full_call(&state, actor, "GET", &scope, Value::Null).await;
    assert_eq!(before["has_unpublished_changes"], false);

    let scan = dry_run(&pool).await.unwrap();
    assert_eq!(scan.affected, 1, "{scan:?}");
    assert!(
        apply(&pool, "wrong-manifest", Some(maintenance))
            .await
            .unwrap_err()
            .to_string()
            .contains("manifest_mismatch")
    );
    assert!(
        apply(&pool, &scan.manifest_digest, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("MIGRATION_ADMIN_ID")
    );
    let applied = apply(&pool, &scan.manifest_digest, Some(maintenance))
        .await
        .unwrap();
    assert_eq!(applied.applied, 1);

    let (status, reopened) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["revision"], 4);
    assert_eq!(reopened["dialect_senses"], saved["dialect_senses"]);
    assert_eq!(
        reopened["draft"].pointer(uk).unwrap()["spelling_speech"]["content"]["text"],
        "centre"
    );
    let (status, after) = full_call(&state, actor, "GET", &scope, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["has_unpublished_changes"], true);
    assert_eq!(after["current"], published);
    let (status, conflict) = full_call(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":3,"draft":old}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["code"], "revision_conflict");
    let previous: Value = sqlx::query_scalar(
        "SELECT document FROM lexicon_next.draft_revisions WHERE entry_id=$1 AND revision=3",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(previous, old);
    let recorded: Uuid = sqlx::query_scalar(
        "SELECT actor_id FROM lexicon_next.draft_revisions WHERE entry_id=$1 AND revision=4",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(recorded, maintenance);
    let refs: Vec<i64> = sqlx::query_scalar("SELECT revision FROM lexicon_next.equivalent_taxonomy_refs WHERE entry_id=$1 AND taxonomy_id=$2 ORDER BY revision")
        .bind(id).bind(taxonomy).fetch_all(&pool).await.unwrap();
    assert_eq!(refs, [3, 4]);
    let current_assets: Vec<Uuid> = sqlx::query_scalar(
        "SELECT asset_id FROM lexicon_next.audio_asset_references WHERE entry_id=$1",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .unwrap();
    let retained_id: Uuid = serde_json::from_value(retained["id"].clone()).unwrap();
    assert_eq!(current_assets, [retained_id]);
    let published_assets: Vec<Uuid> = sqlx::query_scalar(
        "SELECT asset_id FROM lexicon_next.publication_audio_references WHERE resource_id=$1",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        std::collections::HashSet::from_iter(published_assets),
        std::collections::HashSet::from([retained_id, removed_id])
    );

    assert!(
        apply(&pool, &scan.manifest_digest, Some(maintenance))
            .await
            .unwrap_err()
            .to_string()
            .contains("manifest_mismatch")
    );
    let clean = dry_run(&pool).await.unwrap();
    assert_eq!(
        apply(&pool, &clean.manifest_digest, None)
            .await
            .unwrap()
            .applied,
        0
    );
    let revisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lexicon_next.draft_revisions WHERE entry_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(revisions, 4);
}

#[sqlx::test]
async fn form_editor_identity_conflict_rolls_back_the_entire_save(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let state = AppState::for_test(pool.clone());
    let (path, saved) = fixture(&state, &pool, actor).await;
    let (_, another) = fixture(&state, &pool, actor).await;
    let original = &saved["draft"]["form_editor"];
    for (pointer, claimed) in [
        // A membership is permanently bound to its original group.
        (
            "/pos/0/form_groups/0/members/0/id",
            &original["pos"][0]["form_groups"][0]["members"][0]["id"],
        ),
        // Root nodes have no parent, but may not switch roles or entries.
        ("/pos/0/pos_id", &original["contents"][0]["id"]),
        (
            "/pos/0/pos_id",
            &another["draft"]["form_editor"]["pos"][0]["pos_id"],
        ),
    ] {
        let mut draft = saved["draft"].clone();
        let mut editor = form_editor();
        let fresh = serde_json::from_value::<Uuid>(editor["contents"][0]["id"].clone()).unwrap();
        *editor.pointer_mut(pointer).unwrap() = claimed.clone();
        draft["form_editor"] = editor;
        let (status, error) = full_call(
            &state,
            actor,
            "PUT",
            &path,
            json!({"expected_revision":2,"draft":draft}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["code"], "stable_node_id_changed");
        let leaked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM lexicon_next.form_editor_nodes WHERE id=$1)",
        )
        .bind(fresh)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!leaked);
    }
    let (_, read) = full_call(&state, actor, "GET", &path, Value::Null).await;
    assert_eq!(read, saved);
}

#[sqlx::test]
async fn workspace_entry_states_preserve_order_permissions_and_batch_bounds(pool: PgPool) {
    let actor = admin(&pool, PUBLISH).await;
    let reader = admin(&pool, &["words.access"]).await;
    let other = admin(&pool, &["sentences.access"]).await;
    let state = AppState::for_test(pool.clone());
    let (_, a) = fixture(&state, &pool, actor).await;
    let b = create(&state, actor).await;
    let (status, body) = full_call(
        &state,
        actor,
        "POST",
        "/workspace/commands",
        list_command("archive", &[(&b, 1)]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let a = a["id"].as_str().unwrap();
    let b = b["id"].as_str().unwrap();
    let url = "/workspace/entry-states?entry_ids=";
    let query = format!("{url}{b},{},{a}", Uuid::now_v7());
    let (status, body) = full_call(&state, reader, "GET", &query, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(body["items"][0]["entry_id"], b);
    assert_eq!(body["items"][0]["status"], "archived");
    assert_eq!(body["items"][1]["entry_id"], a);
    assert_eq!(body["items"][1]["revision"], 2);
    assert_eq!(body["items"][1]["current"], Value::Null);
    assert_eq!(body["items"][1]["has_unpublished_changes"], true);
    assert_eq!(
        full_call(&state, other, "GET", &query, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    let ids = (0..50)
        .map(|_| Uuid::now_v7().to_string())
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        full_call(&state, reader, "GET", &format!("{url}{ids}"), Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    for invalid in [
        "".to_owned(),
        format!("{a},{a}"),
        format!("{a},{ids}"),
        Uuid::nil().to_string(),
        "bad".to_owned(),
    ] {
        assert_eq!(
            full_call(
                &state,
                reader,
                "GET",
                &format!("{url}{invalid}"),
                Value::Null
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[sqlx::test]
async fn grammar_multi_sub_pos_publication_and_retry(pool: PgPool) {
    use crate::account_deletion_support::{call as student_call, setup_bound};
    let (state, student) = setup_bound(&pool).await;
    let actor = admin(&pool, PUBLISH).await;
    let (path, saved) = fixture(&state, &pool, actor).await;
    let mut draft = saved["draft"].clone();
    let grammar = Uuid::now_v7();
    draft["grammar_structures"] = json!([{"id":grammar,"part_of_speech":"noun","sub_pos_codes":["N-COUNT","N-UNCOUNT"],"variants":[{"id":Uuid::now_v7(),"locale":"en","content":{"version":2,"text":"centre","annotations":[]}}]}]);
    let mut other = draft["senses"][0].clone();
    other["id"] = json!(Uuid::now_v7());
    for field in ["definitions", "equivalents"] {
        for row in other[field].as_array_mut().unwrap() {
            row["id"] = json!(Uuid::now_v7());
        }
    }
    draft["senses"].as_array_mut().unwrap().push(other);
    for (sense, code) in draft["senses"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(["N-COUNT", "N-UNCOUNT"])
    {
        sense["sub_pos"] = json!(code);
        for row in sense["definitions"].as_array_mut().unwrap() {
            row.as_object_mut().unwrap().remove("grammar_unbound");
            row["grammar_structure_id"] = json!(grammar);
        }
    }
    let preview_path = format!("{path}/publication-preview");
    let publish_path = format!("{path}/publications");
    let read_path = format!("{path}/publication");
    for (rev, codes) in [
        (2, json!(["N-COUNT", "N-UNCOUNT"])),
        (3, json!(["N-COUNT"])),
        (4, json!(["N-UNCOUNT", "N-COUNT"])),
    ] {
        draft["grammar_structures"][0]["sub_pos_codes"] = codes;
        let (status, saved) = full_call(
            &state,
            actor,
            "PUT",
            &format!("{path}?multi-grammar"),
            json!({"expected_revision":rev,"draft":draft}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["draft"]["senses"], draft["senses"]);
        let base = json!({"base_revision":rev+1,"base_lifecycle_revision":1});
        let (status, preview) =
            request(&state, actor, "POST", &preview_path, &base, MULTI_GRAMMAR).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        if rev == 3 {
            let ids: Vec<_> = preview["issues"]
                .as_array()
                .unwrap()
                .iter()
                .map(|issue| {
                    assert_eq!(issue["field"], "grammar_structure_id");
                    &issue["node_id"]
                })
                .collect();
            assert_eq!(
                ids,
                draft["senses"][1]["definitions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| &row["id"])
                    .collect::<Vec<_>>()
            );
            continue;
        }
        assert_eq!(preview["can_publish"], true, "{preview}");
        if rev == 2 {
            continue;
        }
        let cmd = command(&preview);
        for (endpoint, body) in [(&preview_path, &base), (&publish_path, &cmd)] {
            assert_eq!(
                request(&state, actor, "POST", endpoint, body, &[]).await.0,
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        let (status, published) =
            request(&state, actor, "POST", &publish_path, &cmd, MULTI_GRAMMAR).await;
        assert_eq!(status, StatusCode::OK, "{published}");
        assert_eq!(
            published["snapshot"]["draft"]["grammar_structures"],
            draft["grammar_structures"]
        );
        for (method, endpoint, body) in [
            ("POST", &publish_path, &cmd),
            ("GET", &read_path, &Value::Null),
        ] {
            assert_eq!(
                request(&state, actor, method, endpoint, body, &[]).await.0,
                StatusCode::UNPROCESSABLE_ENTITY
            );
            let (status, response) =
                request(&state, actor, method, endpoint, body, MULTI_GRAMMAR).await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response.get("current").unwrap_or(&response), &published);
        }
    }

    let detail = format!(
        "/api/v1/dictionary/entries/{}",
        saved["id"].as_str().unwrap()
    );
    let (status, dictionary) = student_call(&state, &student, "GET", &detail, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{dictionary}");
    let pos = &dictionary["content"]["pos"][0];
    assert_eq!(pos["grammar_structures"].as_array().unwrap().len(), 1);
    assert_eq!(pos["grammar_structures"][0]["id"], json!(grammar));
    let senses = pos["senses"].as_array().unwrap();
    assert_eq!(senses.len(), 2);
    for sense in senses {
        let definitions = sense["definitions"].as_array().unwrap();
        assert!(!definitions.is_empty());
        assert!(
            definitions
                .iter()
                .all(|row| row["grammar_structure_id"] == json!(grammar))
        );
    }
    sqlx::query(
        "UPDATE catalog.sub_parts_of_speech SET code='N-UNCOUNT-CHANGED' WHERE code='N-UNCOUNT'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let url = format!("{path}/view?target_locale=en-US&medium_locale=zh-Hans");
    let (status, view) = request(&state, actor, "GET", &url, &Value::Null, MULTI_GRAMMAR).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["grammar_structures"], json!([]));
    assert!(
        view["grammar_issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["node_id"] == json!(grammar) && issue["field"] == "sub_pos")
    );
    assert_eq!(
        view["senses"][0]["target_definitions"][0]["grammar_structure_id"],
        json!(grammar)
    );
    assert!(
        view["senses"][1]["target_definitions"][0]
            .get("grammar_structure_id")
            .is_none()
    );
}
