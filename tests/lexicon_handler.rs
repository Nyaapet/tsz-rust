//! 旧版词库的创建退役契约，以及历史草稿的编辑、查询和发布回归。

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use futures_util::{StreamExt, stream};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{Connection, PgPool};
use tower::ServiceExt;
use uuid::Uuid;

use tsz_rust::{
    admin::{AdminRepository, AdminRole, NewAdmin},
    config::SmartLexiconV3Flags,
    lexicon::dto::SurfacePolicyNameV2,
    lexicon::normalization::HEADWORD_NORMALIZATION_VERSION,
    lexicon::validation::MAX_STEP_CONTENT_BODY_BYTES,
    platform,
    state::AppState,
};

static PRE_RETIRE_MIGRATOR: std::sync::LazyLock<sqlx::migrate::Migrator> =
    std::sync::LazyLock::new(|| {
        let mut migrator = sqlx::migrate!("./migrations");
        migrator.migrations = migrator
            .migrations
            .into_owned()
            .into_iter()
            .filter(|migration| migration.version <= 20261230220000)
            .collect::<Vec<_>>()
            .into();
        migrator
    });

#[path = "lexicon_handler/batch4.rs"]
mod batch4;
#[path = "lexicon_handler/batch5.rs"]
mod batch5;
#[path = "lexicon_handler/dubbing_updates.rs"]
mod dubbing_updates;
#[path = "lexicon_handler/publication_audio.rs"]
mod publication_audio;
use publication_audio::{
    audio_forms, confirm_audio, fixture_state, generated_profile, publish_reviewed_v3,
    save_publishable_forms,
};
#[path = "lexicon_handler/assistant.rs"]
mod assistant;
#[path = "lexicon_handler/fixtures.rs"]
mod fixtures;
#[path = "lexicon_handler/historical.rs"]
mod historical;
use historical::historical_word;
#[path = "lexicon_handler/shared_forms.rs"]
mod shared_forms;
#[path = "lexicon_handler/spelling_markup.rs"]
mod spelling_markup;

const ROOT: &str = "/api/v1/admin/lexicon";

#[derive(Clone, Default)]
struct TestRouterStats {
    router_builds: usize,
    router_build_us: u128,
    http_us: u128,
    requests: BTreeMap<&'static str, usize>,
    request_ids: HashSet<String>,
}

struct TestRouterScope {
    state_address: usize,
    router: axum::Router,
    stats: Arc<Mutex<TestRouterStats>>,
}

tokio::task_local! {
    static TEST_ROUTER: TestRouterScope;
}

// Only callers explicitly entering this scope reuse a router. The immutable
// state borrow spans the future; another state, even using the same pool, falls
// back to building its own router. No router survives the scope or test.
async fn with_test_router<F: std::future::Future>(
    state: &AppState,
    future: F,
) -> (F::Output, TestRouterStats) {
    let stats = Arc::new(Mutex::new(TestRouterStats {
        router_builds: 1,
        ..Default::default()
    }));
    let router_started = std::time::Instant::now();
    let router = tsz_rust::router(state.clone());
    stats.lock().unwrap().router_build_us = router_started.elapsed().as_micros();
    let scope = TestRouterScope {
        state_address: std::ptr::from_ref(state) as usize,
        router,
        stats: stats.clone(),
    };
    let result = TEST_ROUTER.scope(scope, future).await;
    let stats = stats.lock().unwrap().clone();
    (result, stats)
}

fn assert_single_router(test: &str, stats: TestRouterStats) {
    assert_eq!(stats.router_builds, 1);
    assert_eq!(
        stats.request_ids.len(),
        stats.requests.values().sum::<usize>()
    );
    eprintln!(
        "{}",
        json!({"ci_test":"handler-router", "test":test, "router_builds":stats.router_builds,
        "router_build_us":stats.router_build_us, "unique_request_ids":stats.request_ids.len(),
        "http_us_cumulative":stats.http_us})
    );
}

fn test_request_kind(method: &Method, uri: &str) -> &'static str {
    let path = uri.split('?').next().unwrap();
    match (method.as_str(), path.strip_prefix(ROOT).unwrap_or(path)) {
        ("POST", "/detections") => "detection",
        ("POST", "/entries") => "create",
        ("GET", "/entries") => "list",
        ("POST", "/entries/publications/batch") => "publish-batch",
        ("POST", path) if path.ends_with("/publication-audio/check") => "audio-check",
        ("POST", path) if path.ends_with("/publication-audio/confirm") => "audio-confirm",
        ("POST", path) if path.ends_with("/steps/forms/impact") => "forms-impact",
        ("PUT", path) if path.ends_with("/steps/forms") => "forms-save",
        ("PUT", path) if path.ends_with("/steps/meanings") => "meanings-save",
        ("GET", path) if path.ends_with("/inbound-references") => "references",
        _ => "other",
    }
}

fn test_router(state: &AppState, kind: &'static str) -> axum::Router {
    TEST_ROUTER
        .try_with(|scope| {
            let same_state = scope.state_address == std::ptr::from_ref(state) as usize;
            {
                let mut stats = scope.stats.lock().unwrap();
                *stats.requests.entry(kind).or_default() += 1;
                if !same_state {
                    stats.router_builds += 1;
                }
            }
            if same_state {
                scope.router.clone()
            } else {
                tsz_rust::router(state.clone())
            }
        })
        .unwrap_or_else(|_| tsz_rust::router(state.clone()))
}

fn record_test_phase(test: &str, phase: &str, started: std::time::Instant) {
    eprintln!(
        "{}",
        json!({"ci_test": test, "phase": phase, "elapsed_ms": started.elapsed().as_millis()})
    );
}
fn test_redis_url() -> String {
    std::env::var("TEST_REDIS_URL")
        .or_else(|_| std::env::var("REDIS_URL"))
        .unwrap_or_else(|_| "redis://127.0.0.1:6379".to_owned())
}

async fn seed_admin(pool: &PgPool) -> Uuid {
    seed_admin_with_role(pool, AdminRole::SuperAdmin).await
}

async fn seed_admin_with_role(pool: &PgPool, role: AdminRole) -> Uuid {
    let ordinary = role == AdminRole::Admin;
    let id = Uuid::now_v7();
    AdminRepository::new(pool.clone())
        .create(NewAdmin {
            id,
            phone: format!("lexicon-{}", id.simple()),
            display_name: "词库测试管理员".to_owned(),
            password_hash: "hashed-password".to_owned(),
            role,
            must_change_password: false,
            created_by_admin_id: None,
        })
        .await
        .expect("seed admin 应成功");
    if ordinary {
        sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) SELECT $1, unnest(ARRAY['words.access','words.create','words.edit','words.associate','words.publish','words.archive','words.restore','words.rollback','sentences.access','sentences.create','sentences.edit','sentences.associate','sentences.publish','sentences.withdraw','sentences.restore','sentences.rollback','speech.generate']), $1")
            .bind(id).execute(pool).await.unwrap();
    }
    id
}

async fn seed_dictionary_word(pool: &PgPool, word: &str) {
    seed_dictionary_term(pool, word, "word", "common_unmarked").await;
}

async fn seed_dictionary_term(pool: &PgPool, term: &str, kind: &str, region_family: &str) {
    let dataset_id: i64 = if let Some(dataset_id) =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status = 'active'")
            .fetch_optional(pool)
            .await
            .expect("应能查询 active dictionary dataset")
    {
        dataset_id
    } else {
        sqlx::query_scalar(
            r#"
            INSERT INTO dictionary.datasets (
                version, source_name, source_version, rules_version,
                terms_sha256, regions_sha256, status
            ) VALUES ($1, 'test', 'v1', 'v1', 'terms', 'regions', 'active')
            RETURNING id
            "#,
        )
        .bind(format!("lexicon-{term}"))
        .fetch_one(pool)
        .await
        .expect("应能插入 active dictionary dataset")
    };
    sqlx::query(
        r#"
        INSERT INTO dictionary.terms (
            dataset_id, normalized_term, term, kind, pos, status,
            sense_count, filtered_cold_sense_count, region_family
        ) VALUES ($1, $2, $2, $3, ARRAY['noun'], 'accepted', 1, 0, $4)
        "#,
    )
    .bind(dataset_id)
    .bind(term)
    .bind(kind)
    .bind(region_family)
    .execute(pool)
    .await
    .expect("应能插入 dictionary term");
}

fn token(state: &AppState, admin_id: Uuid) -> String {
    state
        .admin_token_manager
        .generate(admin_id, AdminRole::Admin.as_str())
        .expect("测试 token 应能签发")
}

// 默认调用模拟当前 api-client；旧页面不发送能力头。
async fn call(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_with_speech_capabilities(
        state,
        method,
        uri,
        bearer,
        idempotency_key,
        body,
        (true, true, true),
    )
    .await
}

async fn call_with_spelling_markup(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Option<Value>,
    markup: bool,
) -> (StatusCode, Value) {
    call_with_capabilities(
        state,
        method,
        uri,
        bearer,
        idempotency_key,
        body,
        (markup, true),
    )
    .await
}

async fn call_with_capabilities(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Option<Value>,
    capabilities: (bool, bool),
) -> (StatusCode, Value) {
    call_with_speech_capabilities(
        state,
        method,
        uri,
        bearer,
        idempotency_key,
        body,
        (capabilities.0, capabilities.1, false),
    )
    .await
}

async fn call_with_speech_capabilities(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Option<Value>,
    capabilities: (bool, bool, bool),
) -> (StatusCode, Value) {
    call_with_phoneme_capabilities(
        state,
        method,
        uri,
        bearer,
        idempotency_key,
        body,
        (capabilities.0, capabilities.1, capabilities.2, true),
    )
    .await
}

async fn call_with_phoneme_capabilities(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Option<Value>,
    capabilities: (bool, bool, bool, bool),
) -> (StatusCode, Value) {
    call_with_form_capability(
        state,
        method,
        uri,
        bearer,
        idempotency_key,
        body,
        capabilities,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn call_with_form_capability(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Option<Value>,
    capabilities: (bool, bool, bool, bool),
    shared_forms: bool,
) -> (StatusCode, Value) {
    call_with_spelling_accent_capability(
        state,
        method,
        uri,
        bearer,
        idempotency_key,
        body,
        capabilities,
        shared_forms,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn call_with_spelling_accent_capability(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Option<Value>,
    capabilities: (bool, bool, bool, bool),
    shared_forms: bool,
    accent_content: bool,
) -> (StatusCode, Value) {
    let (markup, formatting, speech, phoneme_speech) = capabilities;
    let request_kind = test_request_kind(&method, uri);
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header("X-TSZ-Voice-Versions", publication_audio::voice_contract());
    if publication_audio::voice_contract() == "v6" {
        builder = builder.header("X-TSZ-Voice-Locales", "v1");
    }
    if markup {
        builder = builder.header("X-TSZ-Spelling-Markup", "v1");
    }
    if speech {
        builder = builder.header("X-TSZ-Spelling-Speech", "v1");
    }
    if accent_content {
        builder = builder.header("X-TSZ-Spelling-Accent-Content", "v1");
    }
    if formatting {
        builder = builder.header("X-TSZ-Sentence-Formatting", "v1");
    }
    if phoneme_speech {
        builder = builder.header("X-TSZ-Phoneme-Speech", "v1");
    }
    if shared_forms {
        builder = builder.header("X-TSZ-Form-Contents", "v1");
    }
    if let Some(idempotency_key) = idempotency_key {
        builder = builder.header("Idempotency-Key", idempotency_key.to_string());
    }
    let body = if let Some(body) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&body).unwrap())
    } else {
        Body::empty()
    };
    let http_started = std::time::Instant::now();
    let response = test_router(state, request_kind)
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let _ = TEST_ROUTER.try_with(|scope| {
        scope.stats.lock().unwrap().http_us += http_started.elapsed().as_micros();
        let request_id = response.headers()["x-request-id"].to_str().unwrap();
        assert!(
            scope
                .stats
                .lock()
                .unwrap()
                .request_ids
                .insert(request_id.to_owned())
        );
    });
    let vary = response.headers().get(header::VARY).cloned();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            panic!(
                "响应应为 JSON：{error}，body={}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    if body
        .get("word")
        .is_some_and(|word| word.get("forms").is_some())
        || body
            .get("words")
            .and_then(Value::as_array)
            .is_some_and(|words| words.iter().any(|word| word.get("forms").is_some()))
        || body.pointer("/publication/word/forms").is_some()
        || body
            .get("publications")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.pointer("/word/forms").is_some())
            })
    {
        assert_eq!(
            vary.as_ref().and_then(|value| value.to_str().ok()),
            Some(
                "x-tsz-spelling-markup, x-tsz-spelling-speech, x-tsz-spelling-accent-content, x-tsz-phoneme-speech, x-tsz-reading-spelling-speech, x-tsz-sentence-formatting, x-tsz-form-contents, x-tsz-form-content-reassignment, x-tsz-multiple-spellings, x-tsz-voice-versions, x-tsz-voice-locales, x-tsz-voice-models"
            )
        );
    }
    (status, body)
}

async fn call_raw(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<&str>,
    body: &[u8],
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(idempotency_key) = idempotency_key {
        builder = builder.header("Idempotency-Key", idempotency_key);
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(builder.body(Body::from(body.to_vec())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "Problem Details 响应应为 JSON：{error}，body={}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, body)
}

async fn call_problem(
    state: &AppState,
    method: Method,
    uri: &str,
    bearer: &str,
    idempotency_key: Option<Uuid>,
    body: Value,
) -> (StatusCode, String, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(idempotency_key) = idempotency_key {
        builder = builder.header("Idempotency-Key", idempotency_key.to_string());
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(
            builder
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "Problem Details 响应应为 JSON：{error}，body={}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, content_type, body)
}

fn rich_text(text: &str) -> Value {
    json!({"version": 1, "text": text, "spans": [], "liaisons": []})
}

fn has_issue(body: &Value, expected_code: &str) -> bool {
    body["field_issues"]
        .as_array()
        .is_some_and(|issues| issues.iter().any(|issue| issue["code"] == expected_code))
}

fn json_uuids(value: &Value) -> HashSet<Uuid> {
    fn collect(value: &Value, output: &mut HashSet<Uuid>) {
        match value {
            Value::String(value) => {
                if let Ok(id) = Uuid::parse_str(value) {
                    output.insert(id);
                }
            }
            Value::Array(values) => {
                for value in values {
                    collect(value, output);
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    collect(value, output);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    let mut output = HashSet::new();
    collect(value, &mut output);
    output
}

fn complete_v3_forms_fixture() -> Value {
    let noun_pos_id = Uuid::now_v7();
    let shared_form_id = Uuid::now_v7();
    let alternate_base_id = Uuid::now_v7();
    let first_group_id = Uuid::now_v7();
    json!({
        "pos": [{
            "pos_id": noun_pos_id,
            "pos": "noun",
            "forms": [{
                "id": shared_form_id,
                "form_type": "base",
                "regional_variants": {
                    "mode": "uk_us",
                    "uk": {
                        "id": Uuid::now_v7(),
                        "dialect": "uk",
                        "spelling": "harbour",
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ˈhɑːbə/",
                            "actual_pron": "hɑːbə",
                            "style": "normal"
                        }]
                    },
                    "us": {
                        "id": Uuid::now_v7(),
                        "dialect": "us",
                        "spelling": "harbor",
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ˈhɑrbər/",
                            "actual_pron": "hɑrbər",
                            "style": "normal"
                        }]
                    }
                }
            }, {
                "id": alternate_base_id,
                "form_type": "base",
                "regional_variants": {
                    "mode": "uk_us",
                    "uk": {
                        "id": Uuid::now_v7(),
                        "dialect": "uk",
                        "spelling": "harbour",
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ˈhɑːbə/",
                            "actual_pron": "hɑːbə",
                            "style": "normal"
                        }]
                    },
                    "us": {
                        "id": Uuid::now_v7(),
                        "dialect": "us",
                        "spelling": "harbor",
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ˈhɑrbər/",
                            "actual_pron": "hɑrbər",
                            "style": "normal"
                        }]
                    }
                }
            }],
            // 一形一组：两个原形挂在同一个通用组里（旧 fixture 让第 2 组共用第一个原形，现已不合法）。
            "form_groups": [{
                "id": first_group_id,
                "is_regular": true,
                "scope": "general",
                "dialect_rules": {"spelling_mode": "distinguish", "phonetic_mode": "distinguish"},
                "members": [
                    {"id": Uuid::now_v7(), "form_id": shared_form_id},
                    {"id": Uuid::now_v7(), "form_id": alternate_base_id}
                ]
            }]
        }]
    })
}

/// 单词性、单原形的最小 V3 词形内容，词面可指定。
fn v3_forms_fixture_for(surface: &str) -> Value {
    let form_id = Uuid::now_v7();
    json!({
        "pos": [{
            "pos_id": Uuid::now_v7(),
            "pos": "noun",
            // 两侧同拼，所以 spelling_mode 是 unified；写成 distinguish 只是恰好被放行，
            // 会让后来者照抄出现实中不存在的形状。
            "forms": [{
                "id": form_id,
                "form_type": "base",
                "regional_variants": {
                    "mode": "uk_us",
                    "uk": {
                        "id": Uuid::now_v7(),
                        "dialect": "uk",
                        "spelling": surface,
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/test/",
                            "actual_pron": "test",
                            "style": "normal"
                        }]
                    },
                    "us": {
                        "id": Uuid::now_v7(),
                        "dialect": "us",
                        "spelling": surface,
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/test/",
                            "actual_pron": "test",
                            "style": "normal"
                        }]
                    }
                }
            }],
            "form_groups": [{
                "id": Uuid::now_v7(),
                "is_regular": true,
                "scope": "general",
                "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "distinguish"},
                "members": [{"id": Uuid::now_v7(), "form_id": form_id}]
            }]
        }]
    })
}

fn complete_v3_meanings_fixture(pos_id: Value) -> Value {
    let sense_group_id = Uuid::now_v7();
    let grammar_id = Uuid::now_v7();
    json!({
        "sense_groups": [{
            "id": sense_group_id,
            "name_zh": "核心义",
            "name_en": "core"
        }],
        "pos": [{
            "pos_id": pos_id,
            "grammar_structures": [{
                "id": grammar_id,
                "variants": [{
                    "id": Uuid::now_v7(),
                    "dialect": "common",
                    "content": rich_text("countable noun")
                }]
            }],
            "senses": [{
                "id": Uuid::now_v7(),
                "sub_pos": "N-COUNT",
                "level": "A1",
                "sense_group_id": sense_group_id,
                "frequency": "100",
                "depends_on_context": false,
                "definitions": [{
                    "definition_mode": "zh_definition",
                    "id": Uuid::now_v7(),
                    "content_id": Uuid::now_v7(),
                    "level": "A1",
                    "grammar_structure_id": grammar_id,
                    "content": rich_text("港口")
                }],
                "sentences": [],
                "relations": []
            }]
        }]
    })
}

async fn create_v3_with_complete_forms(state: &AppState, pool: &PgPool, bearer: &str) -> Value {
    create_v3_forms_fixture(state, pool, bearer, false, true).await
}

// Explicit opt-in for pre-existing tests whose fixture intentionally creates homonyms.
async fn create_v3_with_annotated_complete_forms(
    state: &AppState,
    pool: &PgPool,
    bearer: &str,
) -> Value {
    create_v3_forms_fixture(state, pool, bearer, true, true).await
}

async fn create_v3_forms_fixture(
    state: &AppState,
    pool: &PgPool,
    bearer: &str,
    annotate: bool,
    audio: bool,
) -> Value {
    let dictionary_term_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dictionary.active_terms WHERE normalized_term = 'harbour')",
    )
    .fetch_one(pool)
    .await
    .expect("应能检查 V3 fixture 词典词条");
    if !dictionary_term_exists {
        seed_dictionary_word(pool, "harbour").await;
    }
    let (status, detection) = call(
        state,
        Method::POST,
        &format!("{ROOT}/detections"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "harbour"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let mut create_input = json!({
        "schema_version": 3,
        "detection_id": detection["detection_id"],
        "kind": "word"
    });
    if let Some(token) = detection["surface_match_page"]["surface_confirmation_token"].as_str() {
        create_input["confirmed_surface_match_token"] = json!(token);
    }
    let (status, created) = if annotate {
        create_annotated_fixture(state, bearer, Uuid::now_v7(), create_input).await
    } else {
        historical_word(state, bearer, Uuid::now_v7(), create_input).await
    };
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entry_id = created["word"]["id"].as_str().unwrap();
    let forms_content = complete_v3_forms_fixture();
    let forms_content = if audio {
        audio_forms(state, entry_id, forms_content).await
    } else {
        forms_content
    };
    let (status, impact) = call(
        state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "content": forms_content.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    let mut forms_input = json!({
        "schema_version": 3,
        "base_revision": 1,
        "intent": "complete",
        "content": forms_content
    });
    if let Some(token) = impact["confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["impact_confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["surface_confirmation_token"].as_str() {
        forms_input["confirmed_surface_match_token"] = json!(token);
    }
    let (mut status, mut saved) = call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        bearer,
        None,
        Some(forms_input.clone()),
    )
    .await;
    if status == StatusCode::CONFLICT && saved["code"] == "surface_match_acknowledgement_required" {
        let mut confirmed = forms_input;
        confirmed["confirmed_surface_match_token"] =
            saved["meta"]["surface_match_page"]["surface_confirmation_token"].clone();
        (status, saved) = call(
            state,
            Method::PUT,
            &format!("{ROOT}/entries/{entry_id}/steps/forms"),
            bearer,
            None,
            Some(confirmed),
        )
        .await;
    }
    assert_eq!(status, StatusCode::OK, "{saved}");
    saved
}

async fn save_v3_forms_after_impact(
    state: &AppState,
    bearer: &str,
    entry_id: &str,
    base_revision: i64,
    intent: &str,
    content: Value,
) -> (Value, Value) {
    let (status, impact) = call(
        state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "content": content.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    let mut input = json!({
        "schema_version": 3,
        "base_revision": base_revision,
        "intent": intent,
        "content": content
    });
    if let Some(token) = impact["confirmation_token"].as_str() {
        input["confirmed_impact_token"] = json!(token);
    }
    if let Some(page) = impact["surface_match_page"].as_object() {
        if let Some(token) = page
            .get("surface_confirmation_token")
            .and_then(Value::as_str)
        {
            input["confirmed_surface_match_token"] = json!(token);
        }
        if let Some(token) = page
            .get("impact_confirmation_token")
            .and_then(Value::as_str)
        {
            input["confirmed_impact_token"] = json!(token);
        }
    }
    let (status, saved) = call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        bearer,
        None,
        Some(input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    (impact, saved)
}

async fn create_legacy_v3_empty_skeleton(state: &AppState, bearer: &str, surface: &str) -> Uuid {
    let (status, detection) = call(
        state,
        Method::POST,
        &format!("{ROOT}/detections"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, created) = create_annotated_fixture(
        state,
        bearer,
        Uuid::now_v7(),
        json!({
            "schema_version":3,"detection_id":detection["detection_id"],"kind":"word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    Uuid::parse_str(created["word"]["id"].as_str().unwrap()).unwrap()
}

fn first_sentence(word: &Value) -> &Value {
    &word["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]
}

/// 当前发布内容的 surface 投影绑在哪条 publication 上——切版本时必须跟着走。
async fn live_surface_publication_ids(pool: &PgPool, entry_id: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        r#"
        SELECT DISTINCT publication_id
        FROM lexicon.surface_sources
        WHERE entry_id = $1
          AND content_scope = 'current_publication'
          AND NOT is_deleted
        "#,
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .expect("应能读取 surface 投影绑定的 publication")
}

async fn rollback_v3_history(
    state: &AppState,
    bearer: &str,
    entry_id: Uuid,
    publication_id: Uuid,
    base_revision: i64,
    base_lifecycle_revision: i64,
) -> (StatusCode, Value) {
    let idempotency_key = Uuid::now_v7();
    let path = format!("{ROOT}/entries/{entry_id}/publications/{publication_id}/rollback");
    let mut body = json!({
        "schema_version": 3,
        "base_revision": base_revision,
        "base_lifecycle_revision": base_lifecycle_revision,
    });
    let (status, response) = call(
        state,
        Method::POST,
        &path,
        bearer,
        Some(idempotency_key),
        Some(body.clone()),
    )
    .await;
    if status != StatusCode::CONFLICT
        || response["code"] != "surface_match_acknowledgement_required"
    {
        return (status, response);
    }
    body["confirmed_surface_match_token"] =
        response["meta"]["surface_match_page"]["surface_confirmation_token"].clone();
    call(
        state,
        Method::POST,
        &path,
        bearer,
        Some(idempotency_key),
        Some(body),
    )
    .await
}

#[sqlx::test]
async fn v3_detection_recovers_an_asymmetric_region_index_in_both_directions(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_term(&pool, "metreprobe", "word", "british_core").await;
    let dataset_id: i64 =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status = 'active'")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.region_surfaces (
            dataset_id, normalized_term, term, region_family, families,
            source_regions, evidence_types, pos, targets, is_headword
        ) VALUES
            ($1, 'a-metreprobe-inflected', 'a-metreprobe-inflected', 'american_core',
             ARRAY['american_core'], ARRAY['US'], ARRAY['spelling'], ARRAY['noun'],
             ARRAY['metreprobe'], false),
            ($1, 'meterprobe', 'meterprobe', 'american_core', ARRAY['american_core'],
             ARRAY['US'], ARRAY['spelling'], ARRAY['noun'], ARRAY['metreprobe'], true),
            ($1, 'metreprobe', 'metreprobe', 'british_core', ARRAY['british_core'],
             ARRAY['GB'], ARRAY['usage'], ARRAY['noun'], ARRAY[]::TEXT[], true)
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.region_evidence (
            dataset_id, normalized_term, evidence_type,
            original_region_tags, raw_tags, pos, targets
        ) VALUES
            ($1, 'a-metreprobe-inflected', 'spelling', ARRAY['US'],
             ARRAY['US', 'past', 'participle'], 'noun', ARRAY['metreprobe']),
            ($1, 'meterprobe', 'spelling', ARRAY['US'], ARRAY['US', 'alternative'],
             'noun', ARRAY['metreprobe'])
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();

    for input in ["meterprobe", "metreprobe"] {
        let (status, response) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/detections"),
            &bearer,
            None,
            Some(json!({
                "schema_version": 3,
                "language": "en",
                "kind": "word",
                "surface": input
            })),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{input} V3 检测失败：{response}");
        assert_eq!(response["builtin_dictionary"]["status"], "matched");
        assert_eq!(
            response["builtin_dictionary"]["suggested_forms"][0]["regional_variants"],
            json!({
                "mode": "uk_us",
                "uk": {"dialect": "uk", "spelling": "metreprobe", "pronunciations": []},
                "us": {"dialect": "us", "spelling": "meterprobe", "pronunciations": []}
            })
        );
    }

    seed_dictionary_term(&pool, "plural-probe", "word", "american_core").await;
    seed_dictionary_term(&pool, "singular-probe", "word", "common_unmarked").await;
    seed_dictionary_term(&pool, "unrelated-spelling-probe", "word", "british_core").await;
    sqlx::query(
        r#"
        INSERT INTO dictionary.region_surfaces (
            dataset_id, normalized_term, term, region_family, families,
            source_regions, evidence_types, pos, targets, is_headword
        ) VALUES
            ($1, 'plural-probe', 'plural-probe', 'american_core', ARRAY['american_core'],
             ARRAY['US'], ARRAY['alias', 'spelling', 'usage'], ARRAY['noun'],
             ARRAY['singular-probe', 'unrelated-spelling-probe'], true),
            ($1, 'singular-probe', 'singular-probe', 'british_core', ARRAY['british_core'],
             ARRAY['UK'], ARRAY['usage'], ARRAY['noun'], ARRAY[]::TEXT[], true),
            ($1, 'unrelated-spelling-probe', 'unrelated-spelling-probe', 'british_core',
             ARRAY['british_core'], ARRAY['UK'], ARRAY['usage'], ARRAY['noun'],
             ARRAY[]::TEXT[], true)
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.region_evidence (
            dataset_id, normalized_term, evidence_type,
            original_region_tags, raw_tags, pos, targets
        ) VALUES
        (
            $1, 'plural-probe', 'alias', ARRAY['US'], ARRAY['US', 'alt-of'],
            'noun', ARRAY['singular-probe']
        ),
        (
            $1, 'plural-probe', 'spelling', ARRAY['US'],
            ARRAY['US', 'abbreviation', 'alternative'], 'noun',
            ARRAY['unrelated-spelling-probe']
        )
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    let (status, unrelated_alias) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "plural-probe"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unrelated_alias}");
    assert_eq!(
        unrelated_alias["builtin_dictionary"]["suggested_forms"][0]["regional_variants"],
        json!({
            "mode": "common",
            "common": {
                "dialect": "common",
                "spelling": "plural-probe",
                "pronunciations": []
            }
        })
    );

    seed_dictionary_term(&pool, "local-probe", "word", "british_core").await;
    seed_dictionary_term(&pool, "local-variant-probe", "word", "american_core").await;
    sqlx::query(
        r#"
        INSERT INTO dictionary.region_surfaces (
            dataset_id, normalized_term, term, region_family, families,
            source_regions, evidence_types, pos, targets, is_headword
        ) VALUES
            ($1, 'local-probe', 'local-probe', 'british_core', ARRAY['british_core'],
             ARRAY['UK'], ARRAY['spelling'], ARRAY['noun'], ARRAY['local-variant-probe'], true),
            ($1, 'local-variant-probe', 'local-variant-probe', 'american_core',
             ARRAY['american_core'], ARRAY['US'], ARRAY['usage'], ARRAY['noun'],
             ARRAY[]::TEXT[], true)
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.region_evidence (
            dataset_id, normalized_term, evidence_type,
            original_region_tags, raw_tags, pos, targets
        ) VALUES (
            $1, 'local-probe', 'spelling', ARRAY['UK'],
            ARRAY['UK', 'alternative', 'slang'], 'noun', ARRAY['local-variant-probe']
        )
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    let (status, local_variant) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "local-probe"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{local_variant}");
    assert_eq!(
        local_variant["builtin_dictionary"]["suggested_forms"][0]["regional_variants"]["mode"],
        "common"
    );
}

#[sqlx::test]
async fn v3_detection_uses_generic_content_alternative_spelling_evidence(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_term(&pool, "formalise", "word", "common_unmarked").await;
    seed_dictionary_term(&pool, "formalize", "word", "common_unmarked").await;
    let dataset_id: i64 =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status = 'active'")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query(
        "UPDATE dictionary.terms SET pos = ARRAY['verb'] WHERE dataset_id = $1 AND normalized_term = ANY($2)",
    )
    .bind(dataset_id)
    .bind(["formalise", "formalize"])
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.content_imports (
            dataset_id, input_sha256, source_locator, source_version,
            record_count, parser_version
        ) VALUES (
            $1, repeat('b', 64), 'https://kaikki.org/test-source',
            'enwiktionary-content-test', 2, 'forms-sounds-v1'
        )
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.entry_contents (
            dataset_id, source_key, normalized_term, pos, senses,
            forms, sounds, source_locator
        ) VALUES
            ($1, 'kaikki:formalise:verb:test', 'formalise', 'verb', '[]'::jsonb,
             '[{"form":"formalize","tags":["alternative"]},
               {"form":"formalises","tags":["present","singular","third-person"]}]'::jsonb,
             '[{"form":"formalises","ipa":"/formalises/"}]'::jsonb,
             'https://kaikki.org/test-source'),
            ($1, 'kaikki:formalize:verb:test', 'formalize', 'verb', '[]'::jsonb,
             '[{"form":"formalise","tags":["alternative"]},
               {"form":"formalizes","tags":["present","singular","third-person"]}]'::jsonb,
             '[]'::jsonb, 'https://kaikki.org/test-source')
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();

    for input in ["formalise", "formalize"] {
        let (status, response) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/detections"),
            &bearer,
            None,
            Some(json!({
                "schema_version": 3,
                "language": "en",
                "kind": "word",
                "surface": input
            })),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{input} V3 检测失败：{response}");
        assert_eq!(
            response["builtin_dictionary"]["coverage"]["pronunciations"], "missing",
            "被删除派生词形上的唯一发音不得继续计入覆盖率"
        );
        assert_eq!(
            response["builtin_dictionary"]["suggested_forms"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "未可靠配对的派生词形不得跨英美侧复制"
        );
        assert_eq!(
            response["builtin_dictionary"]["provenance"]["forms"],
            json!({"name": "test", "version": "enwiktionary-content-test"})
        );
        assert_eq!(
            response["builtin_dictionary"]["suggested_forms"][0]["regional_variants"],
            json!({
                "mode": "uk_us",
                "uk": {"dialect": "uk", "spelling": "formalise", "pronunciations": []},
                "us": {"dialect": "us", "spelling": "formalize", "pronunciations": []}
            })
        );
    }

    seed_dictionary_term(&pool, "abbrev-probe", "word", "common_unmarked").await;
    seed_dictionary_term(&pool, "expanded-probe", "word", "common_unmarked").await;
    sqlx::query(
        r#"
        INSERT INTO dictionary.entry_contents (
            dataset_id, source_key, normalized_term, pos, senses,
            forms, sounds, source_locator
        ) VALUES
            ($1, 'kaikki:abbrev-probe:noun:test', 'abbrev-probe', 'noun', '[]'::jsonb,
             '[{"form":"expanded-probe","tags":["alternative","abbreviation"]}]'::jsonb,
             '[]'::jsonb, 'https://kaikki.org/test-source'),
            ($1, 'kaikki:expanded-probe:noun:test', 'expanded-probe', 'noun', '[]'::jsonb,
             '[{"form":"expanded-probes","tags":["plural"]}]'::jsonb,
             '[]'::jsonb, 'https://kaikki.org/test-source')
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    let (status, rejected_candidate) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "abbrev-probe"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rejected_candidate}");
    assert_eq!(
        rejected_candidate["builtin_dictionary"]["suggested_forms"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "被拒绝 candidate 的复数词形不得污染源词建议"
    );
}

/// 整步草稿内容的请求体上限：axum 默认 2 MiB 装不下塞满的词条（2000 节点），
/// 所以这三条路由单独放宽到 MAX_STEP_CONTENT_BODY_BYTES；其余接口维持默认值。
/// 超限只能报 413 payload_too_large——退化成 422 会让前端把「录太多」当成「格式错」。
///
/// 边界逐字节钉死：上限本身必须被接受、上限 +1 必须被拒。对外文档给的是同一个数字，
/// 一旦实现与文档漂移（例如把 2000 × 4 KiB 当成 8 MiB），这里立刻红。
#[sqlx::test]
async fn step_content_body_limit_is_raised_bounded_and_scoped_per_route(pool: PgPool) {
    // 镜像 axum-core 私有的 DEFAULT_LIMIT（ext_traits/request.rs），没有公开 API 可引用。
    // axum 升级后若这个默认值变了，下面「批量接口仍吃默认值」那段会失败——那是依赖漂移，
    // 不是本改动回归。
    const AXUM_DEFAULT_BODY_LIMIT: usize = 2 * 1024 * 1024;

    // 编译期就钉死，不用等测试跑起来：
    // 上限必须真的高于框架默认值，且必须等于文档 §13.2 对外承诺的精确值。
    const {
        assert!(
            MAX_STEP_CONTENT_BODY_BYTES > AXUM_DEFAULT_BODY_LIMIT,
            "放宽必须真的高于框架默认值，否则这条改动没有意义"
        );
        // 这个数字对外散在三处，改了要一起改，否则前端拿到的是旧值：
        //   1. docs/frontend-integration.md §13.2（表格、警告框、TS 常量）
        //   2. src/lexicon/handler/commands.rs 三条路由的 utoipa 413 description
        //   3. 本断言自身
        assert!(
            MAX_STEP_CONTENT_BODY_BYTES == 8_192_000,
            "整步内容上限变了：请同步 frontend-integration.md §13.2、三条路由的 utoipa 413 description，以及本断言"
        );
    }

    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis);
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let entry_id = Uuid::now_v7();

    // 形状不合 DTO 但结构完整的 JSON：能读完就是 422，读不完才是 413。
    // 用它把「请求体被完整读入」与「词条是否存在」解耦。
    let envelope = r#"{"not_a_field":""}"#.len();
    let body_of_exactly = |total: usize| {
        assert!(
            total >= envelope,
            "目标字节数至少要装得下 JSON 外壳（{envelope} 字节）"
        );
        let padding = "a".repeat(total - envelope);
        let body = format!(r#"{{"not_a_field":"{padding}"}}"#).into_bytes();
        assert_eq!(body.len(), total, "构造的请求体应恰好是目标字节数");
        body
    };

    // 三条路由都放宽了，三条都要验——只测两条的话，漏挂 layer 的第三条不会红。
    let step_content_routes = [
        (
            Method::PUT,
            format!("{ROOT}/entries/{entry_id}/steps/forms"),
        ),
        (
            Method::PUT,
            format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        ),
        (
            Method::POST,
            format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        ),
    ];

    // 恰好等于上限：必须被完整读入（走到 DTO 反序列化才失败），不能是 413。
    let at_limit = body_of_exactly(MAX_STEP_CONTENT_BODY_BYTES);
    for (method, uri) in &step_content_routes {
        let (status, problem) =
            call_raw(&state, method.clone(), uri, &bearer, None, &at_limit).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "恰好等于上限的请求体应被接受并读完：{uri} → {problem}"
        );
        assert_eq!(problem["code"], "invalid_request_body");
    }

    // 上限 +1：必须 413，且是 payload_too_large 而不是 invalid_request_body。
    let over_limit = body_of_exactly(MAX_STEP_CONTENT_BODY_BYTES + 1);
    for (method, uri) in &step_content_routes {
        let (status, problem) =
            call_raw(&state, method.clone(), uri, &bearer, None, &over_limit).await;
        assert_eq!(
            status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "上限 +1 应被拒：{uri} → {problem}"
        );
        assert_eq!(problem["code"], "payload_too_large");
        assert_eq!(problem["type"], "urn:tsz:problem:payload_too_large");
    }

    let over_axum_default = body_of_exactly(AXUM_DEFAULT_BODY_LIMIT + 4_096);

    // 放宽是逐路由的：不承载整步内容的接口仍然吃 axum 默认值。
    let idempotency_key = Uuid::now_v7().to_string();
    let (status, problem) = call_raw(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/restore-batch"),
        &bearer,
        Some(&idempotency_key),
        &over_axum_default,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "批量接口不应跟着放宽：{problem}"
    );
    assert_eq!(problem["code"], "payload_too_large");
}

#[sqlx::test]
async fn v3_reading_styles_persist_and_round_trip_independently(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let initial = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = initial["word"]["id"].as_str().unwrap();
    let mut forms = initial["word"]["forms"].clone();
    let pronunciations =
        &mut forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["pronunciations"];
    let template = pronunciations[0].clone();
    let styles = ["normal", "citation", "strong", "weak"];
    *pronunciations = Value::Array(
        styles
            .iter()
            .map(|style| {
                let mut pronunciation = template.clone();
                pronunciation["id"] = json!(Uuid::now_v7());
                pronunciation["style"] = json!(style);
                pronunciation
            })
            .collect(),
    );
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        entry_id,
        initial["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms.clone(),
    )
    .await;
    assert_eq!(saved["word"]["forms"], forms);
    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(reloaded["word"]["forms"], forms);
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT style FROM lexicon.v3_pronunciations WHERE entry_id = $1 AND form_variant_id = $2 ORDER BY ordinal"
    ).bind(Uuid::parse_str(entry_id).unwrap())
        .bind(Uuid::parse_str(forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["id"].as_str().unwrap()).unwrap())
        .fetch_all(&pool).await.unwrap();
    assert_eq!(stored, styles);

    let down =
        include_str!("../migrations/20261016010000_add_citation_pronunciation_style.down.sql");
    let up = include_str!("../migrations/20261016010000_add_citation_pronunciation_style.up.sql");
    let mut tx = pool.begin().await.unwrap();
    let rollback = sqlx::raw_sql(down).execute(&mut *tx).await;
    assert!(matches!(rollback, Err(sqlx::Error::Database(ref error))
        if error.code().as_deref() == Some("23514")));
    tx.rollback().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("DELETE FROM lexicon.v3_pronunciations WHERE entry_id = $1 AND style = 'citation'")
        .bind(Uuid::parse_str(entry_id).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    let rollback = sqlx::raw_sql(down).execute(&mut *tx).await;
    assert!(matches!(rollback, Err(sqlx::Error::Database(ref error))
        if error.message().contains("citation readings must be preserved")));
    tx.rollback().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("DELETE FROM lexicon.v3_pronunciations WHERE entry_id = $1 AND style = 'citation'")
        .bind(Uuid::parse_str(entry_id).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE lexicon.entry_editor_projection SET forms = jsonb_set(forms, '{pos,0,forms,0,regional_variants,uk,pronunciations,1,style}', '\"normal\"') WHERE entry_id = $1")
        .bind(Uuid::parse_str(entry_id).unwrap()).execute(&mut *tx).await.unwrap();
    let mut publication_tx = tx.begin().await.unwrap();
    sqlx::query("INSERT INTO lexicon.entry_publications (id,entry_id,publication_number,source_revision,content_schema_version,snapshot,snapshot_hash,published_by_admin_id) VALUES ($1,$2,1,1,3,$3,$4,$5)")
        .bind(Uuid::now_v7()).bind(Uuid::parse_str(entry_id).unwrap())
        .bind(json!({"forms": forms})).bind(b"task133".as_slice()).bind(admin_id)
        .execute(&mut *publication_tx).await.unwrap();
    let rollback = sqlx::raw_sql(down).execute(&mut *publication_tx).await;
    assert!(matches!(rollback, Err(sqlx::Error::Database(ref error))
        if error.message().contains("citation readings must be preserved")));
    publication_tx.rollback().await.unwrap();

    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    let constraint: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'lexicon_v3_pronunciations_style_check'"
    ).fetch_one(&mut *tx).await.unwrap();
    assert!(!constraint.contains("citation"));
    sqlx::raw_sql(up).execute(&mut *tx).await.unwrap();
    let remaining: Vec<String> = sqlx::query_scalar(
        "SELECT style FROM lexicon.v3_pronunciations WHERE entry_id = $1 ORDER BY style",
    )
    .bind(Uuid::parse_str(entry_id).unwrap())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(!remaining.is_empty());
    assert!(
        remaining
            .iter()
            .all(|style| ["normal", "strong", "weak"].contains(&style.as_str()))
    );
    tx.rollback().await.unwrap();
}

#[sqlx::test]
async fn v3_persists_all_three_group_dialect_rule_combinations(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let surface = format!("v3rules{}", admin_id.simple());
    seed_dictionary_word(&pool, &surface).await;
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entry_id = Uuid::parse_str(created["word"]["id"].as_str().unwrap()).unwrap();

    let uu_pos_id = Uuid::now_v7();
    let uu_form_id = Uuid::now_v7();
    let ud_pos_id = Uuid::now_v7();
    let ud_form_id = Uuid::now_v7();
    let dd_pos_id = Uuid::now_v7();
    let dd_form_id = Uuid::now_v7();
    let content = json!({
        "pos": [{
            "pos_id": uu_pos_id,
            "pos": "noun",
            "forms": [{
                "id": uu_form_id,
                "form_type": "base",
                "regional_variants": {
                    "mode": "common",
                    "common": {
                        "id": Uuid::now_v7(),
                        "dialect": "common",
                        "spelling": format!("{surface}-uu"),
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/uu/",
                            "actual_pron": "uu",
                            "style": "normal"
                        }]
                    }
                }
            }],
            "form_groups": [{
                "id": Uuid::now_v7(),
                "is_regular": true,
                "scope": "general",
                "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
                "members": [{"id": Uuid::now_v7(), "form_id": uu_form_id}]
            }]
        }, {
            "pos_id": ud_pos_id,
            "pos": "verb",
            "forms": [{
                "id": ud_form_id,
                "form_type": "base",
                "regional_variants": {
                    "mode": "uk_us",
                    "uk": {
                        "id": Uuid::now_v7(),
                        "dialect": "uk",
                        "spelling": format!("{surface}-ud"),
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ud-uk/",
                            "actual_pron": "ud-uk",
                            "style": "normal"
                        }]
                    },
                    "us": {
                        "id": Uuid::now_v7(),
                        "dialect": "us",
                        "spelling": format!("{surface}-ud"),
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ud-us/",
                            "actual_pron": "ud-us",
                            "style": "normal"
                        }]
                    }
                }
            }],
            "form_groups": [{
                "id": Uuid::now_v7(),
                "is_regular": true,
                "scope": "general",
                "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "distinguish"},
                "members": [{"id": Uuid::now_v7(), "form_id": ud_form_id}]
            }]
        }, {
            "pos_id": dd_pos_id,
            "pos": "adjective",
            "forms": [{
                "id": dd_form_id,
                "form_type": "base",
                "regional_variants": {
                    "mode": "uk_us",
                    "uk": {
                        "id": Uuid::now_v7(),
                        "dialect": "uk",
                        "spelling": format!("{surface}-dd-uk"),
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/dd-uk/",
                            "actual_pron": "dd-uk",
                            "style": "normal"
                        }]
                    },
                    "us": {
                        "id": Uuid::now_v7(),
                        "dialect": "us",
                        "spelling": format!("{surface}-dd-us"),
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/dd-us/",
                            "actual_pron": "dd-us",
                            "style": "normal"
                        }]
                    }
                }
            }],
            "form_groups": [{
                "id": Uuid::now_v7(),
                "is_regular": false,
                "scope": "general",
                "dialect_rules": {"spelling_mode": "distinguish", "phonetic_mode": "distinguish"},
                "members": [{"id": Uuid::now_v7(), "form_id": dd_form_id}]
            }]
        }]
    });

    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &entry_id.to_string(),
        1,
        "complete",
        content,
    )
    .await;
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["pos_id"],
        uu_pos_id.to_string()
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][1]["pos_id"],
        ud_pos_id.to_string()
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][2]["pos_id"],
        dd_pos_id.to_string()
    );
    let stored: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT form_group.spelling_mode, form_group.phonetic_mode
        FROM lexicon.v3_form_groups form_group
        JOIN lexicon.entry_pos pos ON pos.id = form_group.entry_pos_id
        WHERE form_group.entry_id = $1
        ORDER BY pos.sort_order, form_group.ordinal
        "#,
    )
    .bind(entry_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        [
            ("unified".to_owned(), "unified".to_owned()),
            ("unified".to_owned(), "distinguish".to_owned()),
            ("distinguish".to_owned(), "distinguish".to_owned())
        ]
    );
    for query in ["", "?include_name_variants=false"] {
        let (status, listed) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries{query}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert!(
            listed["words"][0].get("name_variants").is_none(),
            "{listed}"
        );
    }
    let (status, listed) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?include_name_variants=true"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed["words"][0]["name_variants"],
        json!([
            {"text": format!("{surface}-uu"), "dialects": ["common"]},
            {"text": format!("{surface}-ud"), "dialects": ["common"]},
            {"text": format!("{surface}-dd-uk"), "dialects": ["uk"]},
            {"text": format!("{surface}-dd-us"), "dialects": ["us"]}
        ])
    );
}

#[sqlx::test]
async fn v3_pronoun_saves_a_fixed_non_base_form_and_round_trips_it(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let surface = format!("v3pronoun{}", admin_id.simple());
    seed_dictionary_word(&pool, &surface).await;

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let entry_id = Uuid::parse_str(created["word"]["id"].as_str().unwrap()).unwrap();
    let mut forms = complete_v3_forms_fixture();
    forms["pos"][0]["pos"] = json!("pronoun");
    forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"] = json!(surface);
    forms["pos"][0]["forms"][0]["regional_variants"]["us"]["spelling"] =
        json!(format!("{surface}us-base"));
    forms["pos"][0]["forms"][1]["regional_variants"]["uk"]["spelling"] =
        json!(format!("{surface}uk"));
    forms["pos"][0]["forms"][1]["regional_variants"]["us"]["spelling"] =
        json!(format!("{surface}us"));
    let mut comparative = forms["pos"][0]["forms"][0].clone();
    let comparative_id = Uuid::now_v7();
    comparative["id"] = json!(comparative_id);
    comparative["form_type"] = json!("comparative");
    comparative["regional_variants"]["uk"]["id"] = json!(Uuid::now_v7());
    comparative["regional_variants"]["uk"]["spelling"] = json!(format!("more-{surface}"));
    comparative["regional_variants"]["uk"]["pronunciations"][0]["id"] = json!(Uuid::now_v7());
    comparative["regional_variants"]["us"]["id"] = json!(Uuid::now_v7());
    comparative["regional_variants"]["us"]["spelling"] = json!(format!("more-{surface}us"));
    comparative["regional_variants"]["us"]["pronunciations"][0]["id"] = json!(Uuid::now_v7());
    forms["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .push(comparative);
    forms["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": Uuid::now_v7(), "form_id": comparative_id}));

    let (_, saved) =
        save_v3_forms_after_impact(&state, &bearer, &entry_id.to_string(), 1, "complete", forms)
            .await;
    assert_eq!(saved["word"]["forms"]["pos"][0]["pos"], "pronoun");
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["form_groups"][0]["dialect_rules"],
        json!({"spelling_mode": "distinguish", "phonetic_mode": "distinguish"})
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][2]["form_type"],
        "comparative"
    );
    assert!(
        saved["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "forms")
    );

    let stored_type: String = sqlx::query_scalar(
        "SELECT form_type FROM lexicon.v3_concrete_forms WHERE entry_id = $1 AND id = $2",
    )
    .bind(entry_id)
    .bind(comparative_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_type, "comparative");
    let stored_rules: (String, String) = sqlx::query_as(
        "SELECT DISTINCT spelling_mode, phonetic_mode FROM lexicon.v3_form_groups WHERE entry_id = $1 AND entry_pos_id = $2",
    )
    .bind(entry_id)
    .bind(Uuid::parse_str(saved["word"]["forms"]["pos"][0]["pos_id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored_rules,
        ("distinguish".to_owned(), "distinguish".to_owned())
    );

    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(
        reloaded["word"]["forms"]["pos"][0]["forms"][2]["id"],
        comparative_id.to_string()
    );
    assert_eq!(
        reloaded["word"]["forms"]["pos"][0]["forms"][2]["form_type"],
        "comparative"
    );
    assert_eq!(
        reloaded["word"]["forms"]["pos"][0]["form_groups"],
        saved["word"]["forms"]["pos"][0]["form_groups"]
    );
}

#[sqlx::test]
async fn v3_meanings_draft_saves_before_forms_complete_but_complete_is_blocked(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let surface = format!("v3draftmeaning{}", admin_id.simple());
    seed_dictionary_word(&pool, &surface).await;
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entry_id = created["word"]["id"].as_str().unwrap();
    let pos_id = Uuid::now_v7();
    let (_, forms_saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        entry_id,
        1,
        "save",
        json!({
            "pos": [{
                "pos_id": pos_id,
                "pos": "noun",
                "forms": [],
                "form_groups": []
            }]
        }),
    )
    .await;
    assert!(
        !forms_saved["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "forms")
    );

    let meanings = json!({
        "sense_groups": [],
        "pos": [{
            "pos_id": pos_id,
            "grammar_structures": [],
            "senses": []
        }]
    });
    let (status, meanings_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "save",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_saved}");
    assert_eq!(meanings_saved["word"]["revision"], 3);
    assert_eq!(meanings_saved["word"]["max_reachable_step"], "forms");
    assert!(
        !meanings_saved["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "meanings")
    );

    let (status, _, blocked) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 3,
            "intent": "complete",
            "content": meanings
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert_eq!(blocked["code"], "step_not_reachable");
    let stored_revision: i64 =
        sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id = $1")
            .bind(Uuid::parse_str(entry_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_revision, 3, "failed complete must not write");
}

/// 语音编辑器在 step 3 写的语法结构标注：三分类不能塌成一类，连读两端的宽度不能丢。
#[sqlx::test]
async fn v3_grammar_form_links_save_first_pronunciation_and_clear(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let initial = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = initial["word"]["id"].as_str().unwrap();
    let mut forms = initial["word"]["forms"].clone();
    let uk = &mut forms["pos"][0]["forms"][0]["regional_variants"]["uk"];
    uk["pronunciations"][0]["synthesis"] =
        json!({"alphabet": "ipa", "ipa": "hɑːbə", "ups": "", "ipa_locale": "en-GB"});
    let mut second = uk["pronunciations"][0].clone();
    second["id"] = json!(Uuid::now_v7());
    second["dict_phonetic"] = json!("/kæt/");
    second["actual_pron"] = json!("kæt");
    second["synthesis"]["ipa"] = json!("kæt");
    uk["pronunciations"].as_array_mut().unwrap().push(second);
    let (_, forms_saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        entry_id,
        initial["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    let forms = &forms_saved["word"]["forms"];
    let form = &forms["pos"][0]["forms"][0];
    let link = json!({
        "id": Uuid::now_v7(), "source_segments": [{"start": 2, "end": 9, "surface": "harbour"}],
        "target_word_id": entry_id, "target_pos_id": forms["pos"][0]["pos_id"],
        "target_form_id": form["id"], "target_variant_id": form["regional_variants"]["uk"]["id"], "target_dialect": "uk"
    });
    let source_id = create_legacy_v3_empty_skeleton(&state, &bearer, "grammar-form-source").await;
    let (status, source) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{source_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{source}");
    let (_, source) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &source_id.to_string(),
        source["word"]["revision"].as_i64().unwrap(),
        "complete",
        v3_forms_fixture_for("grammar-form-source"),
    )
    .await;
    let mut source_meanings =
        complete_v3_meanings_fixture(source["word"]["forms"]["pos"][0]["pos_id"].clone());
    let source_variant = &mut source_meanings["pos"][0]["grammar_structures"][0]["variants"][0];
    source_variant["content"] = json!({"version": 2, "text": "a harbour", "annotations": []});
    let mut source_link = link.clone();
    source_link["id"] = json!(Uuid::now_v7());
    source_variant["form_links"] = json!([source_link]);
    let source_saved = save_v3_meanings(&state, &bearer, &source, source_meanings).await;
    let (status, references) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}/inbound-references"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{references}");
    let reference = references["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "grammar_form_link")
        .expect("词形关联必须保护被引用的词形");
    assert_eq!(reference["target"]["form_id"], form["id"]);
    assert_eq!(reference["stale"], false);
    assert!(reference["target"].get("sense_id").is_none());
    let (status, blocked) = call(&state, Method::POST, &format!("{ROOT}/entries/{entry_id}/archive"), &bearer, Some(Uuid::now_v7()), Some(json!({"base_revision": forms_saved["word"]["revision"], "base_lifecycle_revision": forms_saved["word"]["lifecycle_revision"]}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert!(
        inbound_reference_conflict_items(&blocked)
            .iter()
            .any(|item| item["kind"] == "grammar_form_link")
    );
    let mut meanings = complete_v3_meanings_fixture(forms["pos"][0]["pos_id"].clone());
    let grammar = &mut meanings["pos"][0]["grammar_structures"][0]["variants"][0];
    grammar["content"] = json!({"version": 2, "text": "a harbour", "annotations": [{"type": "pause", "at": 1, "duration_ms": 500}]});
    grammar["form_links"] = json!([link]);
    let saved = save_v3_meanings(&state, &bearer, &forms_saved, meanings).await;
    let variant = &saved["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0];
    assert_eq!(variant["form_links"][0]["target_form_id"], form["id"]);
    assert!(variant["form_links"][0].get("target_sense_id").is_none());
    assert_eq!(variant["content"]["text"], "a harbour");
    let annotations = variant["content"]["annotations"].as_array().unwrap();
    assert!(annotations.iter().any(|item| item["type"] == "pause"));
    let phonemes: Vec<_> = annotations
        .iter()
        .filter(|item| item["type"] == "phoneme")
        .collect();
    assert_eq!(phonemes.len(), 1);
    assert_eq!(phonemes[0]["phoneme"], "hɑːbə");
    let (status, fetched) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fetched["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0],
        *variant
    );
    let mut removed_form = saved["word"]["forms"].clone();
    removed_form["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    removed_form["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .retain(|member| member["form_id"] != form["id"]);
    let impact = preview_v3_forms_impact(
        &state,
        &bearer,
        entry_id,
        saved["word"]["revision"].as_i64().unwrap(),
        &removed_form,
    )
    .await;
    assert!(
        impact["blocked_references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reference| {
                reference["kind"] == "grammar_form_link"
                    && reference["source"]["entry_id"] == entry_id
                    && reference["target"]["form_id"] == form["id"]
            }),
        "自身语法结构引用必须进入词形删除影响：{impact}"
    );
    assert_eq!(impact["requires_confirmation"], true, "{impact}");
    assert!(impact["confirmation_token"].is_string(), "{impact}");
    let (status, _, missing_confirmation) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": saved["word"]["revision"],
            "intent": "save",
            "content": removed_form
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{missing_confirmation}");
    assert_eq!(
        missing_confirmation["code"],
        "downstream_confirmation_required"
    );
    let (status, self_references) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}/inbound-references"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{self_references}");
    assert!(
        self_references["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reference| {
                reference["kind"] == "grammar_form_link"
                    && reference["source"]["entry_id"] == entry_id
            })
    );
    let removed_pos = preview_v3_forms_impact(
        &state,
        &bearer,
        entry_id,
        saved["word"]["revision"].as_i64().unwrap(),
        &json!({"pos": []}),
    )
    .await;
    assert!(
        !removed_pos["blocked_references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reference| {
                reference["kind"] == "grammar_form_link"
                    && reference["source"]["entry_id"] == entry_id
            }),
        "随词性移除的语法结构不得产生自身引用影响：{removed_pos}"
    );
    let mut cleared = writable_v3_meanings(&saved);
    cleared["pos"][0]["grammar_structures"][0]["variants"][0]["form_links"] = json!([]);
    let cleared = save_v3_meanings(&state, &bearer, &saved, cleared).await;
    let annotations = cleared["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0]
        ["content"]["annotations"]
        .as_array()
        .unwrap();
    assert!(annotations.iter().all(|item| item["type"] != "phoneme"));
    assert!(annotations.iter().any(|item| item["type"] == "pause"));
    let (status, publication) = publish_reviewed_v3(&state, &bearer, &cleared).await;
    assert_eq!(status, StatusCode::CREATED, "{publication}");
    let (status, current) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    let mut changed_forms = current["word"]["forms"].clone();
    changed_forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["pronunciations"][0]["synthesis"]
        ["ipa"] = json!("bæd");
    let (_, target_changed) = save_v3_forms_after_impact(
        &state,
        &bearer,
        entry_id,
        current["word"]["revision"].as_i64().unwrap(),
        "complete",
        changed_forms,
    )
    .await;
    let resaved = save_v3_meanings(
        &state,
        &bearer,
        &source_saved,
        writable_v3_meanings(&source_saved),
    )
    .await;
    let grammar = &resaved["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0];
    assert!(
        grammar["form_links"][0]
            .get("target_publication_id")
            .is_none(),
        "不得把明确选择的草稿静默改绑到旧发布版"
    );
    assert!(
        grammar["content"]["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "phoneme" && item["phoneme"] == "bæd")
    );
    let (status, archived_source) = call(&state, Method::POST, &format!("{ROOT}/entries/{source_id}/archive"), &bearer, Some(Uuid::now_v7()), Some(json!({"base_revision": resaved["word"]["revision"], "base_lifecycle_revision": resaved["word"]["lifecycle_revision"]}))).await;
    assert_eq!(status, StatusCode::OK, "{archived_source}");
    let (status, archived_target) = call(&state, Method::POST, &format!("{ROOT}/entries/{entry_id}/archive"), &bearer, Some(Uuid::now_v7()), Some(json!({"base_revision": target_changed["word"]["revision"], "base_lifecycle_revision": target_changed["word"]["lifecycle_revision"]}))).await;
    assert_eq!(status, StatusCode::OK, "{archived_target}");
    let (status, blocked_restore) = call(&state, Method::POST, &format!("{ROOT}/entries/{source_id}/restore"), &bearer, Some(Uuid::now_v7()), Some(json!({"restore_as":"draft","base_revision": archived_source["word"]["revision"], "base_lifecycle_revision": archived_source["word"]["lifecycle_revision"]}))).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{blocked_restore}"
    );
    assert!(
        blocked_restore
            .to_string()
            .contains("grammar_form_link_invalid")
    );
    }).await;
    assert_single_router(
        "v3_grammar_form_links_save_first_pronunciation_and_clear",
        router_stats,
    );
}

#[sqlx::test]
async fn sentence_formats_persist_in_definitions_and_shared_sentences(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let forms_saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let mut meanings =
        complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());
    let rich = json!({"version":2,"text":"a harbour today","annotations":[
        {"type":"pause","at":1,"duration_ms":500},
        {"type":"bold","start":2,"end":9},
        {"type":"underline","start":2,"end":9},
        {"type":"italic","start":3,"end":7},
        {"type":"liaison","start":8,"end":11}
    ]});
    let sense = &mut meanings["pos"][0]["senses"][0];
    let sense_id = sense["id"].clone();
    let grammar_id = sense["definitions"][0]["grammar_structure_id"].clone();
    sense["definitions"].as_array_mut().unwrap().push(json!({
        "definition_mode":"en_sentence","id":Uuid::now_v7(),"level":"A1","grammar_structure_id":grammar_id,
        "content":{"mode":"unified","common":{"id":Uuid::now_v7(),"origin":"manual","value":rich}}
    }));
    let (status, saved) = call(&state, Method::PUT, &format!("{ROOT}/entries/{entry_id}/steps/meanings"), &bearer, None,
        Some(json!({"schema_version":3,"base_revision":forms_saved["word"]["revision"],"intent":"complete","content":meanings}))).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let canonical = saved["word"]["meanings"]["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["value"].clone();
    assert_eq!(canonical["annotations"].as_array().unwrap().len(), 5);
    let (status, reread) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reread}");
    assert_eq!(
        reread["word"]["meanings"]["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["value"],
        canonical
    );
    let form = &forms_saved["word"]["forms"]["pos"][0]["forms"][0];
    let link = json!({"id":Uuid::now_v7(),"source_dialect":"common","source_segments":[{"start":2,"end":9,"surface":"harbour"}],"target":{"state":"linked","target_entry_id":entry_id,"target_pos_id":forms_saved["word"]["forms"]["pos"][0]["pos_id"],"target_base_form_id":form["id"],"target_form_id":form["id"],"target_variant_id":form["regional_variants"]["uk"]["id"],"target_sense_id":sense_id}});
    let translation_id = Uuid::now_v7();
    let (status, sentence) = call(&state, Method::POST, &format!("{ROOT}/sentences"), &bearer, Some(Uuid::now_v7()), Some(json!({
        "source_entry_id":entry_id,"source_sense_id":sense_id,
        "content":{"sentence":{"id":Uuid::now_v7(),"level":"A1","en_text":{"mode":"unified","common":{"id":Uuid::now_v7(),"origin":"manual","value":canonical}},"zh_text_id":translation_id,"zh_text":rich_text("今天的港口"),"zh_translations":[{"id":translation_id,"band":"word_for_word","language":"zh","content":rich_text("今天的港口")}],"links":[]},"annotations":[link]}
    }))).await;
    assert_eq!(status, StatusCode::OK, "{sentence}");
    let sentence_id = sentence["id"].as_str().unwrap();
    let (status, reread) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/sentences/{sentence_id}?view=draft"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reread}");
    assert_eq!(
        reread["content"]["sentence"]["en_text"]["common"]["value"],
        canonical
    );
}

#[sqlx::test]
async fn v3_grammar_annotations_keep_levels_and_liaison_adjustments(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let forms_saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let pos_id = forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone();
    let mut meanings = complete_v3_meanings_fixture(pos_id);
    meanings["pos"][0]["grammar_structures"][0]["variants"][0]["content"] = json!({
        "version": 2,
        "text": "countable noun",
        "annotations": [
            {"type": "italic", "start": 1, "end": 12},
            {"type": "emphasis", "start": 10, "end": 14, "level": "grammar"},
            // 起点锚点是 "le"、终点锚点是 "n"：两端宽度不同，退化成单字母就会被这条测出来。
            {"type": "liaison", "start": 7, "end": 11, "start_len": 2, "left_offset_pct": -15, "right_offset_pct": 20, "end_len": 1},
            {"type": "emphasis", "start": 0, "end": 9, "level": "function"}
        ]
    });
    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "complete",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // 缺省宽度不上 wire：end_len 是 1，所以不出现。
    let canonical = json!([
        {"type": "emphasis", "start": 0, "end": 9, "level": "function"},
        {"type": "italic", "start": 1, "end": 12},
        {"type": "liaison", "start": 7, "end": 11, "start_len": 2, "left_offset_pct": -15, "right_offset_pct": 20},
        {"type": "emphasis", "start": 10, "end": 14, "level": "grammar"}
    ]);
    assert_eq!(
        saved["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0]["content"]["annotations"],
        canonical,
        "保存响应应原样带回三分类、连读端点宽度与偏移"
    );

    let (status, refetched) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refetched}");
    assert_eq!(
        refetched["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0]["content"]
            ["annotations"],
        canonical,
        "刷新页面读回的也必须是同一份标注"
    );
}

/// 音色 / 语速是「这段文本将来怎么合成」的配置，必须跟着词条落库；
/// V3 → V2 → V3 往返会吞掉它，所以这条一路走到 GET 才算数。
#[sqlx::test]
async fn v3_sense_group_voice_editor(pool: PgPool) {
    publication_audio::with_generated_contract(async {
        let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
        let state = fixture_state(pool.clone(), redis)
            .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
        let admin_id = seed_admin(&pool).await;
        let bearer = token(&state, admin_id);
        let word =
            create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["A harbour sentence."])
                .await;
        assert!(
            word["word"]["meanings"]["sense_groups"][0]
                .get("name_en_rich")
                .is_none()
        );
        let mut meanings = word["word"]["meanings"].clone();
        let text = meanings["sense_groups"][0]["name_en"]
            .as_str()
            .unwrap()
            .to_owned();
        let rich = json!({"version":2,"text":text,"annotations":[]});
        let profile = generated_profile(
            &state,
            admin_id,
            json!({"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":10}]}),
            rich.clone(),
        )
        .await;
        meanings["sense_groups"][0]["name_en_rich"] = rich.clone();
        meanings["sense_groups"][0]["voice_profile"] = profile.clone();
        let saved = save_v3_meanings(&state, &bearer, &word, meanings).await;
        let assert_fields = |body: &Value| {
            assert_eq!(
                body["word"]["meanings"]["sense_groups"][0]["name_en_rich"],
                rich
            );
            assert_eq!(
                body["word"]["meanings"]["sense_groups"][0]["voice_profile"],
                profile
            );
        };
        assert_fields(&saved);
        let (status, fetched) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries/{}", word["word"]["id"].as_str().unwrap()),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{fetched}");
        assert_fields(&fetched);
        let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
        assert_eq!(status, StatusCode::CREATED, "{published}");
        assert_fields(&published);
    })
    .await;
}

#[sqlx::test]
async fn v3_voice_profiles_persist_on_grammar_and_english_variants(pool: PgPool) {
    publication_audio::with_generated_contract(async {

    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let word =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["A harbour sentence."])
            .await;

    // 没配过的节点不该带这个键，否则未同步 spec 的前端会把响应判为非法。
    assert!(
        !serde_json::to_string(&word["word"]["meanings"])
            .unwrap()
            .contains("voice_profile"),
        "未配置时 voice_profile 不能出现在响应里"
    );

    // A complete catalog exceeds the former 20-item limit; also cover the new boundary.
    let mut grammar_profile = json!({"voices": (0..2000).map(|index| json!({"voice_id": format!("voice-{index}"), "enabled": index % 2 == 0, "rate_percent": if index % 2 == 0 { -25 } else { 10 }, "pitch_semitones":2, "style":"cheerful"})).collect::<Vec<_>>()});
    let sentence_profile = json!({"voices": [
        {"voice_id":"jenny", "enabled":false, "rate_percent":-20, "pitch_semitones":2, "style":"cheerful", "version_id":Uuid::now_v7(), "version_name":"慢读", "locale":"en-US"},
        {"voice_id":"jenny", "enabled":true, "rate_percent":20, "pitch_semitones":2, "style":"cheerful", "version_id":Uuid::now_v7(), "version_name":"自然", "locale":"en-US"},
        {"voice_id":"sonia", "enabled":true, "rate_percent":0, "version_id":Uuid::now_v7(), "version_name":"英式", "locale":"en-GB"}
    ]});
    // Keep the full candidate boundary; only catalog-backed selections publish.
    for voice in grammar_profile["voices"].as_array_mut().unwrap() {
        voice["enabled"] = json!(false);
    }
    grammar_profile["voices"][0] = json!({"voice_id":"sonia","enabled":true,"rate_percent":-25});
    let grammar_content = json!({"version":2,"text":"countable noun","annotations":[]});
    let sentence_content = json!({"version":2,"text":"A harbour sentence.","annotations":[]});
    let grammar_profile =
        generated_profile(&state, admin_id, grammar_profile, grammar_content.clone()).await;
    let sentence_profile =
        generated_profile(&state, admin_id, sentence_profile, sentence_content.clone()).await;
    let mut meanings = word["word"]["meanings"].clone();
    meanings["pos"][0]["grammar_structures"][0]["variants"][0]["content"] = grammar_content;
    meanings["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["value"] =
        sentence_content;
    meanings["pos"][0]["grammar_structures"][0]["variants"][0]["voice_profile"] =
        grammar_profile.clone();
    meanings["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["voice_profile"] =
        sentence_profile.clone();
    let saved = save_v3_meanings(&state, &bearer, &word, meanings).await;

    let assert_profiles = |body: &Value, label: &str| {
        assert_eq!(
            body["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0]["voice_profile"],
            grammar_profile,
            "{label}：语法结构变体的音色配置丢了"
        );
        assert_eq!(
            body["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["voice_profile"],
            sentence_profile,
            "{label}：英文例句变体的音色配置丢了"
        );
    };
    assert_profiles(&saved, "保存响应");

    let (status, refetched) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{}", word["word"]["id"].as_str().unwrap()),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refetched}");
    assert_profiles(&refetched, "刷新页面");

    let entry_id = word["word"]["id"].as_str().unwrap();
    let legacy_response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{ROOT}/entries/{entry_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(legacy_response.status(), StatusCode::OK);
    let legacy: Value = serde_json::from_slice(
        &legacy_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let legacy_profile = &legacy["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["en_text"]
        ["common"]["voice_profile"];
    assert_eq!(legacy_profile["voices"].as_array().unwrap().len(), 2);
    assert!(!legacy_profile.to_string().contains("version_id"));
    let legacy_save = tsz_rust::router(state.clone()).oneshot(Request::builder()
        .method(Method::PUT).uri(format!("{ROOT}/entries/{entry_id}/steps/meanings"))
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"schema_version":3,"base_revision":saved["word"]["revision"],"intent":"save","content":legacy["word"]["meanings"]}).to_string())).unwrap()).await.unwrap();
    assert_eq!(legacy_save.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 发布路径上还有两处 V2 往返，配置同样不能在这里蒸发。
    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    assert_profiles(&published, "发布响应");
    let snapshot_before: Value = sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE entry_id=$1 ORDER BY publication_number DESC LIMIT 1")
        .bind(Uuid::parse_str(entry_id).unwrap()).fetch_one(&pool).await.unwrap();
    let mut changed = published["word"]["meanings"].clone();
    changed["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["voice_profile"]["voices"]
        [0]["version_name"] = json!("草稿改名");
    save_v3_meanings(&state, &bearer, &published, changed).await;
    let snapshot_after: Value = sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE entry_id=$1 ORDER BY publication_number DESC LIMIT 1")
        .bind(Uuid::parse_str(entry_id).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(
        snapshot_after, snapshot_before,
        "草稿改名不能改写已发布配音版本"
    );

    }).await;
}

#[sqlx::test]
async fn v3_voice_profile_rejects_out_of_range_rate_and_oversized_voice_list(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let forms_saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let pos_id = forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone();

    for profile in [
        json!({"voices": [{"voice_id":"sonia","enabled":true,"rate_percent":101}]}),
        json!({"voices": [{"voice_id":"sonia","enabled":true,"rate_percent":-51}]}),
        json!({"voices": [{"voice_id":"sonia","enabled":true,"rate_percent":0},{"voice_id":"sonia","enabled":false,"rate_percent":10}]}),
        json!({"voices": [{"voice_id":"","enabled":false,"rate_percent":0}]}),
        json!({"voices": (0..2001).map(|index| json!({"voice_id":format!("v{index}"),"enabled":false,"rate_percent":0})).collect::<Vec<_>>()}),
    ] {
        let mut meanings = complete_v3_meanings_fixture(pos_id.clone());
        meanings["pos"][0]["grammar_structures"][0]["variants"][0]["voice_profile"] =
            profile.clone();
        let (status, _, problem) = call_problem(
            &state,
            Method::PUT,
            &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
            &bearer,
            None,
            json!({
                "schema_version": 3,
                "base_revision": forms_saved["word"]["revision"],
                "intent": "save",
                "content": meanings
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{profile}: {problem}"
        );
        assert!(
            has_issue(&problem, "voice_profile_invalid"),
            "{profile}: {problem}"
        );
    }

    // 已下线的发音人 alias 不做外键式校验：形状合法就存得进去。
    let mut meanings = complete_v3_meanings_fixture(pos_id);
    meanings["pos"][0]["grammar_structures"][0]["variants"][0]["voice_profile"] = json!({"voices": [{"voice_id":"a-voice-that-no-longer-exists","enabled":false,"rate_percent":100}]});
    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "save",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
}

#[sqlx::test]
async fn v3_definition_grammar_is_optional_for_draft_but_required_for_complete_and_validate(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let forms_saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let pos_id = forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone();
    let mut meanings = complete_v3_meanings_fixture(pos_id);
    meanings["pos"][0]["senses"][0]["definitions"][0]
        .as_object_mut()
        .unwrap()
        .remove("grammar_structure_id");

    let (status, draft_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "save",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{draft_saved}");

    let revision = draft_saved["word"]["revision"].as_i64().unwrap();
    let (status, validation) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/validate"),
        &bearer,
        None,
        Some(json!({"schema_version": 3, "base_revision": revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validation}");
    assert_eq!(validation["valid"], false, "{validation}");
    assert!(
        validation["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| {
                issue["node_id"] == meanings["pos"][0]["senses"][0]["definitions"][0]["id"]
                    && issue["field"] == "grammar_structure_id"
                    && issue["code"] == "definition_invalid"
            })
    );

    let (status, _, blocked) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": revision,
            "intent": "complete",
            "content": meanings
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{blocked}");
    assert!(
        blocked["field_issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| {
                issue["field"] == "grammar_structure_id"
                    && issue["code"] == "definition_invalid"
                    && issue["message"] == "请选择语法结构"
            })
    );
}

#[sqlx::test]
async fn v3_complete_forms_require_pos_and_recompute_meanings_completion(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let forms_saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let noun_pos_id = forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone();

    let (status, meanings_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "complete",
            "content": complete_v3_meanings_fixture(noun_pos_id)
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_saved}");
    assert!(
        meanings_saved["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "meanings")
    );

    let adjective_pos_id = Uuid::now_v7();
    let adjective_form_id = Uuid::now_v7();
    let mut expanded_forms = meanings_saved["word"]["forms"].clone();
    expanded_forms["pos"].as_array_mut().unwrap().push(json!({
        "pos_id": adjective_pos_id,
        "pos": "adjective",
        "forms": [{
            "id": adjective_form_id,
            "form_type": "base",
            "regional_variants": {
                "mode": "common",
                "common": {
                    "id": Uuid::now_v7(),
                    "dialect": "common",
                    "spelling": format!("adjectival{}", admin_id.simple()),
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "/ədʒ/",
                        "actual_pron": "ədʒ",
                        "style": "normal"
                    }]
                }
            }
        }],
        "form_groups": [{
            "id": Uuid::now_v7(),
            "is_regular": true,
            "scope": "general",
            "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
            "members": [{"id": Uuid::now_v7(), "form_id": adjective_form_id}]
        }]
    }));
    let (status, expanded) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": meanings_saved["word"]["revision"],
            "intent": "complete",
            "content": expanded_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{expanded}");
    assert!(
        expanded["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "forms")
    );
    assert!(
        !expanded["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "meanings"),
        "新增词性后旧 meanings completion 必须失效：{expanded}"
    );

    let mut all_meanings =
        complete_v3_meanings_fixture(expanded["word"]["forms"]["pos"][0]["pos_id"].clone());
    let mut adjective_meanings = complete_v3_meanings_fixture(json!(adjective_pos_id));
    adjective_meanings["pos"][0]["senses"][0]["sub_pos"] = json!("ADJ");
    all_meanings["sense_groups"].as_array_mut().unwrap().extend(
        adjective_meanings["sense_groups"]
            .as_array()
            .unwrap()
            .iter()
            .cloned(),
    );
    all_meanings["pos"].as_array_mut().unwrap().extend(
        adjective_meanings["pos"]
            .as_array()
            .unwrap()
            .iter()
            .cloned(),
    );
    let (status, meanings_recompleted) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": expanded["word"]["revision"],
            "intent": "complete",
            "content": all_meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_recompleted}");
    assert!(
        meanings_recompleted["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "meanings")
    );

    let mut reduced_forms = meanings_recompleted["word"]["forms"].clone();
    reduced_forms["pos"].as_array_mut().unwrap().pop();
    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": meanings_recompleted["word"]["revision"],
            "content": reduced_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_eq!(impact["requires_confirmation"], true, "{impact}");
    let (status, reduced) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": meanings_recompleted["word"]["revision"],
            "intent": "complete",
            "confirmed_impact_token": impact["confirmation_token"],
            "content": reduced_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reduced}");
    assert!(
        !reduced["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "meanings"),
        "删除词性后 meanings completion 也必须失效：{reduced}"
    );

    let stored_revision = reduced["word"]["revision"].as_i64().unwrap();
    let (status, _, rejected) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": stored_revision,
            "intent": "complete",
            "content": {"pos": []}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(has_issue(&rejected, "pos_required"), "{rejected}");
    let persisted_revision: i64 =
        sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id = $1")
            .bind(Uuid::parse_str(entry_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(persisted_revision, stored_revision, "失败请求不得写入");
}

#[sqlx::test]
async fn v3_draft_without_any_form_stays_listed(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    // 内置词典没收录的短语：建出来只有管理员确认过的词面摘要，没有任何词性与词形。
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "phrase",
            "surface": "a piece of cake"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");

    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "phrase",
            "headwords": { "mode": "unified", "common": "a piece of cake" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entry_id = created["word"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        created["word"]["forms"]["pos"],
        json!([]),
        "词典没收录时不应凭空补词性：{created}"
    );

    let (status, list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["page"]["total"], 1,
        "还没填词形的在途草稿必须留在列表里，否则管理员建完就找不回：{list}"
    );
    assert_eq!(list["words"][0]["id"], json!(entry_id), "{list}");
    assert_eq!(
        list["words"][0]["presentation"]["label"],
        json!("a piece of cake"),
        "列表按管理员确认过的词面显示：{list}"
    );

    // 翻到空页时总数走的是另一条 count 查询，口径必须与主查询一致。
    let (status, empty_page) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=9&page_size=20"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty_page}");
    assert_eq!(empty_page["words"], json!([]), "{empty_page}");
    assert_eq!(
        empty_page["page"]["total"], list["page"]["total"],
        "空页回退的总数要与主查询一致：{empty_page}"
    );
}

#[sqlx::test]
async fn related_search_matches_whole_words_only(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    for surface in ["a piece of cake", "apple pie"] {
        create_published_v3_phrase(&state, &pool, &bearer, surface, json!([])).await;
    }

    let search = |q: &str| {
        let path = format!(
            "{ROOT}/entries/related-search?q={}&page_size=20",
            q.replace(' ', "%20")
        );
        let bearer = bearer.clone();
        let state = &state;
        async move {
            let (status, body) = call(state, Method::GET, &path, &bearer, None, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let mut labels = body["results"]
                .as_array()
                .expect("结果必须是数组")
                .iter()
                .map(|item| {
                    item["presentation"]["label"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect::<Vec<_>>();
            labels.sort();
            labels
        }
    };

    // 半截拼写不算词：ap 既不是 apple 也不是 pie。
    assert!(search("ap").await.is_empty(), "半截拼写不该命中任何词条");
    // 完整单词命中含它的短语。
    assert_eq!(search("apple").await, vec!["apple pie".to_owned()]);
    // 短语里的独立单词同样算数。
    assert_eq!(search("a").await, vec!["a piece of cake".to_owned()]);
    // 关键词本身是短语时按整条词面比，否则它反而搜不到自己。
    assert_eq!(
        search("a piece of cake").await,
        vec!["a piece of cake".to_owned()]
    );
}

#[sqlx::test]
async fn v3_empty_variant_shells_save_without_surfaces_but_cannot_complete(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let current = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = current["word"]["id"].as_str().unwrap();
    let entry_uuid = Uuid::parse_str(entry_id).unwrap();
    let mut shells = current["word"]["forms"].clone();
    shells["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"] = json!("  ");
    shells["pos"][0]["forms"][0]["regional_variants"]["us"]["spelling"] = json!("\n");
    shells["pos"][0]["forms"][1]["regional_variants"]["uk"]["spelling"] = json!("");
    shells["pos"][0]["forms"][1]["regional_variants"]["us"]["spelling"] = json!("\t");

    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": current["word"]["revision"],
            "intent": "save",
            "content": shells
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"],
        ""
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["us"]["spelling"],
        ""
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][1]["regional_variants"]["uk"]["spelling"],
        ""
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][1]["regional_variants"]["us"]["spelling"],
        ""
    );
    let stored_shells: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.v3_form_variants WHERE entry_id = $1 AND spelling = '' AND normalized_spelling = ''",
    )
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_shells, 4);
    let active_surfaces: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.surface_sources WHERE entry_id = $1 AND content_schema_version = 3 AND content_scope = 'draft' AND is_deleted = FALSE",
    )
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active_surfaces, 0, "空拼写骨架不得生成 surface");

    let (status, detail) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "空拼写骨架必须仍可按 ID 编辑：{detail}"
    );
    let (status, list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["words"].as_array().unwrap().len(),
        1,
        "未完成草稿必须能从列表找回：{list}"
    );
    assert_eq!(list["words"][0]["id"], entry_id);
    assert_eq!(list["words"][0]["presentation"]["label"], "harbour");
    assert_eq!(
        list["words"][0]["presentation"]["matched_surfaces"],
        json!([])
    );
    assert_eq!(list["words"][0]["status"], "draft");
    assert_eq!(list["page"]["total"], 1, "分页总数必须与主列表一致：{list}");
    let outsider = token(&state, seed_admin(&pool).await);
    for page in [1, 2] {
        let (status, filtered) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries?page={page}&page_size=20&q=harbour&status=draft"),
            &outsider,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{filtered}");
        assert_eq!(
            filtered["page"]["total"], 1,
            "其他管理员也应能搜索到占用名称的草稿：{filtered}"
        );
        assert_eq!(
            filtered["words"].as_array().unwrap().len(),
            usize::from(page == 1)
        );
    }
    // 旧草稿没有初始主词字段，仍应通过检测快照找回。
    sqlx::query("UPDATE lexicon.v3_entry_state SET initial_headwords = NULL, initial_headword_keys = NULL WHERE entry_id = $1")
        .bind(entry_uuid)
        .execute(&pool)
        .await
        .unwrap();
    let (_, legacy_list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?q=harbour"),
        &outsider,
        None,
        None,
    )
    .await;
    assert_eq!(legacy_list["words"][0]["id"], entry_id);
    assert_eq!(legacy_list["words"][0]["presentation"]["label"], "harbour");
    let (_, legacy_page) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?q=harbour&page=2&page_size=20"),
        &outsider,
        None,
        None,
    )
    .await;
    assert_eq!(legacy_page["words"], json!([]));
    assert_eq!(legacy_page["page"]["total"], 1);
    let (status, stats) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/stats"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total"], 1, "统计必须包含可见的未完成草稿：{stats}");

    let (status, _, rejected) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": saved["word"]["revision"],
            "intent": "complete",
            "content": saved["word"]["forms"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(
        has_issue(&rejected, "variant_spelling_required"),
        "{rejected}"
    );
}

#[sqlx::test]
async fn v3_form_storage_uses_the_authoritative_surface_normalization(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let detection_surface = format!("v3normalize{}", admin_id.simple());
    seed_dictionary_word(&pool, &detection_surface).await;
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": detection_surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entry_id = Uuid::parse_str(created["word"]["id"].as_str().unwrap()).unwrap();
    let pos_id = Uuid::now_v7();
    let form_id = Uuid::now_v7();
    let variant_id = Uuid::now_v7();
    let group_id = Uuid::now_v7();
    let (_, _saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &entry_id.to_string(),
        1,
        "complete",
        json!({
            "pos": [{
                "pos_id": pos_id,
                "pos": "noun",
                "forms": [{
                    "id": form_id,
                    "form_type": "base",
                    "regional_variants": {
                        "mode": "common",
                        "common": {
                            "id": variant_id,
                            "dialect": "common",
                            "spelling": "  It\u{2019}s\u{3000}Well\u{2014}Known  ",
                            "origin": "manual",
                            "pronunciations": [{
                                "id": Uuid::now_v7(),
                                "dict_phonetic": "/test/",
                                "actual_pron": "test",
                                "style": "normal"
                            }]
                        }
                    }
                }],
                "form_groups": [{
                    "id": group_id,
                    "is_regular": true,
                    "scope": "general",
                    "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
                    "members": [{"id": Uuid::now_v7(), "form_id": form_id}]
                }]
            }]
        }),
    )
    .await;

    let (spelling, normalized_spelling, normalization_version): (String, String, i16) =
        sqlx::query_as(
            r#"
            SELECT spelling, normalized_spelling, normalization_version
            FROM lexicon.v3_form_variants
            WHERE id = $1 AND entry_id = $2
            "#,
        )
        .bind(variant_id)
        .bind(entry_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(spelling, "It’s Well—Known");
    assert_eq!(normalized_spelling, "it's well-known");
    assert_eq!(normalization_version, HEADWORD_NORMALIZATION_VERSION);
    let projected: Vec<(String, String, i16)> = sqlx::query_as(
        r#"
        SELECT DISTINCT surface, normalized_surface, normalization_version
        FROM lexicon.surface_sources
        WHERE entry_id = $1
          AND source_node_id = $2
          AND content_schema_version = 3
          AND content_scope = 'draft'
          AND is_deleted = FALSE
        "#,
    )
    .bind(entry_id)
    .bind(variant_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        projected,
        vec![(
            spelling,
            normalized_spelling,
            HEADWORD_NORMALIZATION_VERSION
        )],
        "canonical V3 row and surface projection must share normalization v1"
    );
}

#[sqlx::test]
async fn v3_text_relation_round_trips_through_publication(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let forms_saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let pending_headword = format!("vthreepending{}", admin_id.simple());
    let pending_gloss = "V3 预定义中文词义";
    let mut meanings =
        complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());
    meanings["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(),
        "relation": "synonym",
        "pending_target_headword": pending_headword,
        "pending_target_gloss": pending_gloss,
        "score": "82.00"
    }]);

    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "complete",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "V3 pending gloss 保存失败：{saved}");
    let saved_relation = &saved["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0];
    assert_eq!(saved_relation["pending_target_headword"], pending_headword);
    assert_eq!(saved_relation["pending_target_gloss"], pending_gloss);

    let (status, validation) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/validate"),
        &bearer,
        None,
        Some(json!({"schema_version": 3, "base_revision": saved["word"]["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validation}");
    assert_eq!(
        validation["valid"], true,
        "文本关联不应阻断发布校验：{validation}"
    );

    // 纯文本关联允许发布，且不得自动创建或绑定目标词条。
    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "文本关联应允许发布：{published}"
    );
    let published_relation = &published["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0];
    assert_eq!(published_relation, saved_relation);
    let snapshot_relation: Value = sqlx::query_scalar(
        "SELECT snapshot->'meanings'->'pos'->0->'senses'->0->'relations'->0 FROM lexicon.entry_publications WHERE entry_id = $1",
    )
    .bind(Uuid::parse_str(entry_id).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(&snapshot_relation, saved_relation);

    let (status, reloaded_source) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "发布后读取 V3 源词条失败：{reloaded_source}"
    );
    let reloaded_relation =
        &reloaded_source["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0];
    assert!(reloaded_relation["target_word_id"].is_null());
    assert_eq!(
        reloaded_relation["pending_target_headword"],
        pending_headword
    );
    assert_eq!(reloaded_relation["pending_target_gloss"], pending_gloss);

    // 纯文本关联词绝不物化成词条：按 surface 投影查，V2 的 entry_headword_keys 已随格式下线。
    let materialized_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT entry_id FROM lexicon.surface_sources WHERE normalized_surface = $1 LIMIT 1",
    )
    .bind(&pending_headword)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert!(
        materialized_id.is_none(),
        "text must never create a target entry"
    );
}

#[sqlx::test]
async fn v3_freetext_relation_saves_and_publishes(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let forms_saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let relation_id = Uuid::now_v7();
    let mut meanings =
        complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());
    // 手输的待建词面就是一段普通文本，草稿期不该拿「合法英文词条名」去卡它。
    meanings["pos"][0]["senses"][0]["relations"] = json!([{
        "id": relation_id,
        "relation": "derivative",
        "pending_target_headword": "暂记：回头查这个词",
        "score": "0.00"
    }]);

    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "save",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "手输文本不该挡住草稿保存：{saved}");
    let saved_relation = &saved["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0];
    assert_eq!(
        saved_relation["pending_target_headword"],
        "暂记：回头查这个词"
    );
    assert!(saved_relation["target_word_id"].is_null());

    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "自由文本关联应允许发布：{published}"
    );
    assert_eq!(
        published["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0],
        *saved_relation
    );
}

/// 搜索游标只绑定查询与稳定排序键，不绑定全库写入事件或首页 total。
#[sqlx::test]
async fn related_search_cursor_survives_writes_and_uses_current_remaining_count(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
        let admin_id = seed_admin(&pool).await;
        let bearer = token(&state, admin_id);
        let first = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
        let (status, first) = publish_reviewed_v3(&state, &bearer, &first).await;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        let second =
            create_ready_v3_annotated_draft_with_sentences(&state, &pool, &bearer, &[]).await;
        let (status, second) = publish_reviewed_v3(&state, &bearer, &second).await;
        assert_eq!(status, StatusCode::CREATED, "{second}");
        let path = format!(
            "{ROOT}/entries/related-search?q=harbour&kind=word&match_mode=exact&page_size=1"
        );
        let (status, page1) = call(&state, Method::GET, &path, &bearer, None, None).await;
        assert_eq!(status, StatusCode::OK, "{page1}");
        assert_eq!(page1["total"], 2);
        assert_eq!(page1["results"][0]["entry_id"], first["word"]["id"]);
        let cursor = page1["next_cursor"].as_str().unwrap();

        // 新建同排序词面的后续目标，同时产生 lexicon.entry/surface_projection outbox 事件。
        let third =
            create_ready_v3_annotated_draft_with_sentences(&state, &pool, &bearer, &[]).await;
        let (status, third) = publish_reviewed_v3(&state, &bearer, &third).await;
        assert_eq!(status, StatusCode::CREATED, "{third}");
        let (status, page2) = call(
            &state,
            Method::GET,
            &format!("{path}&cursor={cursor}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "跨页写入不能使搜索游标失效：{page2}"
        );
        assert_eq!(page2["results"][0]["entry_id"], second["word"]["id"]);
        assert_eq!(page2["total"], 3);
        let next = page2["next_cursor"]
            .as_str()
            .expect("不能用首页 total=2 提前截断第三项");
        let (status, page3) = call(
            &state,
            Method::GET,
            &format!("{path}&cursor={next}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page3}");
        assert_eq!(page3["results"][0]["entry_id"], third["word"]["id"]);
        assert!(page3["next_cursor"].is_null(), "{page3}");

        // 已返回项的正常草稿写入也不影响重放同一个分页请求。
        let content =
            complete_v3_meanings_fixture(first["word"]["forms"]["pos"][0]["pos_id"].clone());
        save_v3_meanings(&state, &bearer, &first, content).await;
        let (status, replay) = call(
            &state,
            Method::GET,
            &format!("{path}&cursor={cursor}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{replay}");
        assert_eq!(replay["results"], page2["results"]);

        // 弱一致并不放开查询参数、管理员身份或签名约束。
        let outsider_id = seed_admin(&pool).await;
        let outsider = token(&state, outsider_id);
        for (search, actor) in [
            (
                format!("{}&cursor={cursor}", path.replace("q=harbour", "q=other")),
                &bearer,
            ),
            (
                format!(
                    "{}&cursor={cursor}",
                    path.replace("page_size=1", "page_size=2")
                ),
                &bearer,
            ),
            (format!("{path}&cursor={cursor}"), &outsider),
            (format!("{path}&cursor=garbage"), &bearer),
        ] {
            let (status, rejected) = call(&state, Method::GET, &search, actor, None, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
            assert_eq!(rejected["field"], "cursor", "{rejected}");
        }

        // 后续目标归档后继续原游标：正常结束而非要求重开搜索。
        let third_id = third["word"]["id"].as_str().unwrap();
        let (status, archived) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/entries/{third_id}/archive"),
            &bearer,
            Some(Uuid::now_v7()),
            Some(json!({
                "base_revision": third["word"]["revision"],
                "base_lifecycle_revision": third["word"]["lifecycle_revision"]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{archived}");
        let (status, end) = call(
            &state,
            Method::GET,
            &format!("{path}&cursor={next}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{end}");
        assert_eq!(end["results"], json!([]));
        assert!(end["next_cursor"].is_null(), "{end}");
    })
    .await;
    assert_single_router(
        "related_search_cursor_survives_writes_and_uses_current_remaining_count",
        router_stats,
    );
}

/// 词条曾发布不代表新增词义已发布；搜索、保存回显与单独发布按具体节点判断。
#[sqlx::test]
async fn candidate_searches_keep_published_senses_and_reject_removed_draft_parameter(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let draft = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let (status, published) = publish_reviewed_v3(&state, &bearer, &draft).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let path =
        format!("{ROOT}/entries/related-search?q=harbour&kind=word&match_mode=exact&page_size=20");
    let (status, unchanged) = call(&state, Method::GET, &path, &bearer, None, None).await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(
        unchanged["results"].as_array().unwrap().len(),
        1,
        "{unchanged}"
    );

    let mut meanings = published["word"]["meanings"].clone();
    let old_sense_id = meanings["pos"][0]["senses"][0]["id"].clone();
    let mut new_sense = meanings["pos"][0]["senses"][0].clone();
    let new_sense_id = json!(Uuid::now_v7());
    new_sense["id"] = new_sense_id.clone();
    for definition in new_sense["definitions"].as_array_mut().unwrap() {
        definition["id"] = json!(Uuid::now_v7());
        definition["content_id"] = json!(Uuid::now_v7());
        definition["content"] = rich_text("新增未发布词义");
    }
    meanings["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(new_sense);
    save_v3_meanings(&state, &bearer, &published, meanings).await;

    let (status, default) = call(&state, Method::GET, &path, &bearer, None, None).await;
    assert_eq!(status, StatusCode::OK, "{default}");
    assert_eq!(default["results"].as_array().unwrap().len(), 1);
    assert!(
        default["results"][0].get("status").is_none(),
        "published is the implicit default: {default}"
    );
    assert_eq!(default["results"][0]["senses"][0]["sense_id"], old_sense_id);
    assert_eq!(default["results"][0]["senses"].as_array().unwrap().len(), 1);

    for include_drafts in [false, true] {
        let (status, rejected) = call(
            &state,
            Method::GET,
            &format!("{path}&include_drafts={include_drafts}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
        let (status, found) = search_component_targets(
            &state,
            &bearer,
            json!({
                "schema_version": 3, "q": "harbour", "kind": "word", "match": "exact",
                "page_size": 200, "include_drafts": include_drafts
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(
            found["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|candidate| candidate["senses"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|sense| sense["sense_id"] == new_sense_id)),
            include_drafts,
            "{found}"
        );
    }

    let (status, candidates) = search_component_targets(
        &state,
        &bearer,
        json!({
            "schema_version": 3, "q": "harbour", "kind": "word", "match": "exact",
            "page_size": 200
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{candidates}");
    let matches = candidates["matches"].as_array().unwrap();
    assert!(!matches.is_empty(), "{candidates}");
    for candidate in matches {
        assert!(candidate["publication_id"].is_string(), "{candidate}");
        let senses = candidate["senses"].as_array().unwrap();
        assert!(!senses.is_empty(), "{candidate}");
        assert!(
            senses.iter().all(|sense| sense["sense_id"] == old_sense_id),
            "published snapshot was replaced by draft: {candidate}"
        );
    }

    let source = create_v3_word_with_relation(
        &state,
        &bearer,
        "wharf",
        json!({
            "id": Uuid::now_v7(), "relation": "synonym", "score": "80.00",
            "target_word_id": published["word"]["id"], "target_sense_id": new_sense_id
        }),
    )
    .await;
    assert_eq!(
        source["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0]["target_status"],
        "draft"
    );
    let (status, rejected) = publish_ready_v3(&state, &bearer, &source).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(
        rejected.to_string().contains("relation_target_unavailable"),
        "{rejected}"
    );

    let mut source_meanings = source["word"]["meanings"].clone();
    source_meanings["pos"][0]["senses"][0]["relations"][0]["target_sense_id"] = old_sense_id;
    let relation = source_meanings["pos"][0]["senses"][0]["relations"][0]
        .as_object_mut()
        .unwrap();
    for field in ["target_headword", "target_gloss", "target_status"] {
        relation.remove(field);
    }
    let repaired = save_v3_meanings(&state, &bearer, &source, source_meanings).await;
    let (status, repaired_publication) = publish_reviewed_v3(&state, &bearer, &repaired).await;
    assert_eq!(status, StatusCode::CREATED, "{repaired_publication}");
}

/// 候选查询不泄漏任何创建者的草稿，也不扩大编辑权限。
#[sqlx::test]
async fn relation_and_discovery_hide_drafts_without_granting_edit_rights(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner_id = seed_admin(&pool).await;
    let owner = token(&state, owner_id);
    let outsider_id = seed_admin_with_role(&pool, AdminRole::Admin).await;
    let outsider = token(&state, outsider_id);

    let owner_forms = create_v3_with_complete_forms(&state, &pool, &owner).await;
    let owner_forms = save_v3_meanings(
        &state,
        &owner,
        &owner_forms,
        complete_v3_meanings_fixture(owner_forms["word"]["forms"]["pos"][0]["pos_id"].clone()),
    )
    .await;
    let owner_entry_id = owner_forms["word"]["id"].as_str().unwrap();

    let search_path =
        format!("{ROOT}/entries/related-search?q=harbour&kind=word&match_mode=exact&page_size=20");
    let (status, outsider_search) =
        call(&state, Method::GET, &search_path, &outsider, None, None).await;
    assert_eq!(status, StatusCode::OK, "{outsider_search}");
    let outsider_results = outsider_search["results"].as_array().unwrap();
    assert_eq!(
        outsider_results.len(),
        0,
        "别人的未发布草稿不得进入关联词候选：{outsider_search}"
    );

    let (status, owner_search) = call(&state, Method::GET, &search_path, &owner, None, None).await;
    assert_eq!(status, StatusCode::OK, "{owner_search}");
    let owner_results = owner_search["results"].as_array().unwrap();
    assert_eq!(
        owner_results.len(),
        0,
        "创建者自己的草稿也不得进入候选：{owner_search}"
    );

    // 句中候选同样只读取已发布快照。
    let discovery_body = json!({
        "schema_version": 3,
        "q": "harbour", "match": "exact",
        "page_size": 20
    });
    let (status, outsider_discovery) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &outsider,
        None,
        Some(discovery_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outsider_discovery}");
    let draft_matches = outsider_discovery["matches"].as_array().unwrap();
    assert!(draft_matches.is_empty(), "{outsider_discovery}");
    let (status, denied) = save_v3_meanings_raw(
        &state,
        &outsider,
        owner_entry_id,
        owner_forms["word"]["revision"].as_i64().unwrap(),
        writable_v3_meanings(&owner_forms),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "候选查询不改变他人草稿的编辑权限：{denied}"
    );

    let (status, owner_discovery) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &owner,
        None,
        Some(discovery_body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{owner_discovery}");
    let owner_matches = owner_discovery["matches"].as_array().unwrap();
    assert!(
        owner_matches.is_empty(),
        "创建者自己的草稿也不得进入发现候选：{owner_discovery}"
    );
}

/// 别人的草稿可被引用并保存，但单独发布必须等待具体目标词义发布。
///
/// 搜索侧由 `relation_and_discovery_hide_drafts_without_granting_edit_rights` 守着；
/// 这条守写入与发布侧：写入面没有 creator 谓词是「可引用」成立的前提，一旦有人给
/// `resolve_relation_targets` 加上过滤，功能会静默失效而搜索那条测试照常绿。
#[sqlx::test]
async fn an_outsider_saves_draft_relation_but_publishes_only_after_target_publication(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner = token(&state, seed_admin(&pool).await);
    let outsider = token(&state, seed_admin(&pool).await);

    // owner 先只保存词义；引用方必须等待该词义发布。
    let target = create_v3_with_complete_forms(&state, &pool, &owner).await;
    let target_id = target["word"]["id"].as_str().unwrap().to_owned();
    let mut target_content =
        complete_v3_meanings_fixture(target["word"]["forms"]["pos"][0]["pos_id"].clone());
    // source 自己的释义同样来自这个夹具（「港口」），目标释义必须换成独有串，
    // 否则回填断言无法自证读的是别人的草稿。
    target_content["pos"][0]["senses"][0]["definitions"][0]["content"] =
        rich_text("别人草稿的港口");
    let target_sense_id = target_content["pos"][0]["senses"][0]["id"].clone();
    let target = save_v3_meanings(&state, &owner, &target, target_content).await;

    // outsider 另起一个词面建词条：同形词要走标注确认，而标注只有创建者能改，
    // 会把这条用例卡在与本次改动无关的那道门上。
    let source_id = create_legacy_v3_empty_skeleton(&state, &outsider, "wharf").await;
    let (_, source) = save_publishable_forms(
        &state,
        &outsider,
        &source_id.to_string(),
        1,
        "complete",
        v3_forms_fixture_for("wharf"),
    )
    .await;
    let relation_id = Uuid::now_v7();
    let mut content =
        complete_v3_meanings_fixture(source["word"]["forms"]["pos"][0]["pos_id"].clone());
    content["pos"][0]["senses"][0]["relations"] = json!([{
        "id": relation_id,
        "relation": "derivative",
        "score": "80.00",
        "target_word_id": target_id,
        "target_sense_id": target_sense_id
    }]);
    let saved = save_v3_meanings(&state, &outsider, &source, content).await;
    let relation = &saved["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0];
    assert_eq!(
        relation["target_sense_id"], target_sense_id,
        "别人的草稿词义应能被绑定：{saved}"
    );
    assert_eq!(
        relation["target_status"], "draft",
        "目标仍是草稿，状态要如实标出：{saved}"
    );
    assert_eq!(
        relation["target_gloss"], "别人草稿的港口",
        "服务端应回填目标草稿的词义快照：{saved}"
    );

    // 保存不阻断草稿依赖，发布与发布前校验必须拒绝，且失败不创建任何发布记录。
    let (status, validation) = call(
        &state,
        Method::POST,
        &format!(
            "{ROOT}/entries/{}/validate",
            saved["word"]["id"].as_str().unwrap()
        ),
        &outsider,
        None,
        Some(json!({"schema_version": 3, "base_revision": saved["word"]["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validation}");
    assert_eq!(validation["valid"], false, "{validation}");
    assert!(
        validation["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["code"] == "relation_target_unavailable"
                && issue["node_id"] == json!(relation_id)),
        "{validation}"
    );
    let (status, rejected) = publish_ready_v3(&state, &outsider, &saved).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(
        rejected.to_string().contains("relation_target_unavailable"),
        "{rejected}"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publications WHERE entry_id = $1")
            .bind(Uuid::parse_str(saved["word"]["id"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let (status, target_published) = publish_reviewed_v3(&state, &owner, &target).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    // 沿用原 revision 发布成功，也证明失败未偷偷修改引用方草稿。
    let (status, published) = publish_reviewed_v3(&state, &outsider, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let (scope, publication_id) = sqlx::query_as::<_, (String, Option<Uuid>)>(
        "SELECT target_content_scope::text, target_publication_id
         FROM lexicon.entry_publication_sense_refs
         WHERE source_node_id = $1
           AND entry_id = $2
           AND reference_kind = 'relation'",
    )
    .bind(relation_id)
    .bind(Uuid::parse_str(saved["word"]["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .expect("发布后应留下一条指向已发布词义的引用行");
    assert_eq!(scope, "publication");
    assert!(publication_id.is_some());
}

/// 撞名机器对**所有**管理员亮出草稿命中（2026-09-08 口径）。
///
/// 此前这里断言的是相反的事：别人的草稿被过滤成空，外人不但看不见，还会静默建出
/// 第二份同名草稿。放开后撞名回到软确认治理——看得见、要 acknowledge、确认后共存。
/// 写权限不受影响，仍由 ensure_draft_writable 守着。
#[sqlx::test]
async fn surface_machinery_shows_other_admins_drafts(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner_id = seed_admin(&pool).await;
    let owner = token(&state, owner_id);
    let outsider_id = seed_admin(&pool).await;
    let outsider = token(&state, outsider_id);

    let owner_forms = create_v3_with_complete_forms(&state, &pool, &owner).await;
    let owner_entry_id = owner_forms["word"]["id"].as_str().unwrap();

    // 检测：别人的未发布草稿现在会亮进 surface warning。
    let detect_body = json!({
        "schema_version": 3,
        "language": "en",
        "kind": "word",
        "surface": "harbour"
    });
    let (status, outsider_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &outsider,
        None,
        Some(detect_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outsider_detection}");
    assert_eq!(
        outsider_detection["requires_acknowledgement"], true,
        "别人的草稿同样构成检测确认前提：{outsider_detection}"
    );
    let outsider_items = outsider_detection["surface_match_page"]["items"]
        .as_array()
        .expect("外人应看到别人草稿的命中");
    assert!(
        outsider_items
            .iter()
            .all(|item| item["match"]["entry_id"] == owner_entry_id),
        "命中应指向 owner 的草稿：{outsider_detection}"
    );

    // 创建者自己检测照旧（防止把过滤改成「谁都看不见」而全绿）。
    let (status, owner_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &owner,
        None,
        Some(detect_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{owner_detection}");
    assert_eq!(owner_detection["requires_acknowledgement"], true);

    // 建档：撞名不是硬拦，acknowledge 之后同名草稿仍可共存。
    let mut create_input = json!({
        "schema_version": 3,
        "detection_id": outsider_detection["detection_id"],
        "kind": "word",
        "annotation": "1",
        "annotation_updates": [{
            "entry_id": owner_entry_id,
            "annotation": "2",
            "base_annotation_revision": owner_forms["word"]["annotation_revision"]
        }]
    });
    if let Some(confirm) =
        outsider_detection["surface_match_page"]["surface_confirmation_token"].as_str()
    {
        create_input["confirmed_surface_match_token"] = json!(confirm);
    }
    let (status, outsider_created) =
        historical_word(&state, &outsider, Uuid::now_v7(), create_input).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "确认撞名后应允许共存：{outsider_created}"
    );
    let outsider_entry_id = outsider_created["word"]["id"].as_str().unwrap().to_string();

    // 词形步：impact 预览会亮出别人的草稿词形，保存需带确认。
    let forms_content = audio_forms(&state, &outsider_entry_id, complete_v3_forms_fixture()).await;
    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{outsider_entry_id}/steps/forms/impact"),
        &outsider,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "content": forms_content.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert!(
        !impact["surface_match_page"].is_null(),
        "词形步应亮出别人的草稿词形：{impact}"
    );
    let mut forms_input = json!({
        "schema_version": 3,
        "base_revision": 1,
        "intent": "complete",
        "content": forms_content
    });
    if let Some(token) = impact["confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["impact_confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["surface_confirmation_token"].as_str() {
        forms_input["confirmed_surface_match_token"] = json!(token);
    }
    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{outsider_entry_id}/steps/forms"),
        &outsider,
        None,
        Some(forms_input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "确认撞名后词形应能保存：{saved}");

    // 可见性是双向的：owner 现在也看得到 outsider 的草稿。
    let (status, owner_redetection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &owner,
        None,
        Some(detect_body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{owner_redetection}");
    let owner_items = owner_redetection["surface_match_page"]["items"]
        .as_array()
        .expect("创建者应看到命中");
    assert!(
        owner_items
            .iter()
            .any(|item| item["match"]["entry_id"] == outsider_entry_id.as_str()),
        "对方的草稿对 owner 同样可见：{owner_redetection}"
    );
}

#[sqlx::test]
async fn other_admins_drafts_require_acknowledgement_and_then_coexist(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner_id = seed_admin(&pool).await;
    let owner = token(&state, owner_id);
    let outsider_id = seed_admin(&pool).await;
    let outsider = token(&state, outsider_id);

    let owner_forms = create_v3_with_complete_forms(&state, &pool, &owner).await;
    let owner_entry_id = owner_forms["word"]["id"].as_str().unwrap();

    // outsider 全链手动走。每一步都刻意先不带 surface token，用「被拒 → 带 token 重来」
    // 证明别人的草稿真的进了重算集合——若直接用会自动 acknowledge 的
    // create_v3_with_complete_forms，过滤退回旧口径时本测试照样绿，就没有判别力了。
    let (status, outsider_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &outsider,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "harbour"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outsider_detection}");
    assert!(
        !outsider_detection["surface_match_page"].is_null(),
        "检测应亮出 owner 的草稿：{outsider_detection}"
    );
    let mut create_input = json!({
        "schema_version": 3,
        "detection_id": outsider_detection["detection_id"],
        "kind": "word",
        "annotation": "1",
        "annotation_updates": [{
            "entry_id": owner_entry_id,
            "annotation": "2",
            "base_annotation_revision": owner_forms["word"]["annotation_revision"]
        }]
    });
    if let Some(token) =
        outsider_detection["surface_match_page"]["surface_confirmation_token"].as_str()
    {
        create_input["confirmed_surface_match_token"] = json!(token);
    }
    let (status, outsider_created) =
        historical_word(&state, &outsider, Uuid::now_v7(), create_input).await;
    assert_eq!(status, StatusCode::CREATED, "{outsider_created}");
    let outsider_entry_id = outsider_created["word"]["id"].as_str().unwrap();
    let forms_content = audio_forms(&state, outsider_entry_id, complete_v3_forms_fixture()).await;
    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{outsider_entry_id}/steps/forms/impact"),
        &outsider,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "content": forms_content.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert!(
        !impact["surface_match_page"].is_null(),
        "词形步应亮出 owner 的草稿词形：{impact}"
    );
    let mut forms_input = json!({
        "schema_version": 3,
        "base_revision": 1,
        "intent": "complete",
        "content": forms_content
    });
    if let Some(impact_token) = impact["confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(impact_token);
    }
    if let Some(token) = impact["surface_match_page"]["impact_confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }

    // 关键判别：词形步重算的命中集合含 owner 的草稿，不确认就存不进去。
    // （确认过一次之后发布期不再重复要求，所以判别力必须落在这一步。）
    let (status, blocked_forms) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{outsider_entry_id}/steps/forms"),
        &outsider,
        None,
        Some(forms_input.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "撞上 owner 的草稿词形，保存必须先确认：{blocked_forms}"
    );
    assert_eq!(
        blocked_forms["code"], "surface_match_acknowledgement_required",
        "{blocked_forms}"
    );
    assert!(
        blocked_forms["meta"]["surface_match_page"]["surface_confirmation_token"].is_string(),
        "确认页应签发 surface token：{blocked_forms}"
    );
    // 被拒的那次让预览快照作废，重取一份——surface 与 impact 两张票必须同源，
    // 混用新旧会换来一个 410 surface_match_snapshot_expired。
    let (status, retry_impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{outsider_entry_id}/steps/forms/impact"),
        &outsider,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "content": forms_input["content"].clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retry_impact}");
    if let Some(token) = retry_impact["confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = retry_impact["surface_match_page"]["impact_confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = retry_impact["surface_match_page"]["surface_confirmation_token"].as_str() {
        forms_input["confirmed_surface_match_token"] = json!(token);
    }
    let (status, outsider_forms) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{outsider_entry_id}/steps/forms"),
        &outsider,
        None,
        Some(forms_input),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "确认后词形应能保存：{outsider_forms}"
    );
    let outsider_meanings =
        complete_v3_meanings_fixture(outsider_forms["word"]["forms"]["pos"][0]["pos_id"].clone());
    let (status, outsider_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{outsider_entry_id}/steps/meanings"),
        &outsider,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": outsider_forms["word"]["revision"],
            "intent": "complete",
            "content": outsider_meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outsider_saved}");

    // 词形步已确认过这批命中，发布期不再重复要求——同名词条就此共存。
    confirm_audio(&state, &outsider, &outsider_saved).await;
    let (status, outsider_published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{outsider_entry_id}/publications"),
        &outsider,
        Some(Uuid::now_v7()),
        Some(json!({
            "schema_version": 3,
            "base_revision": outsider_saved["word"]["revision"]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "确认后同名词条应可共存发布：{outsider_published}"
    );

    // owner 随后发布：对 outsider 已发布词面的警告照常（已发布内容全员可见）。
    let owner_meanings =
        complete_v3_meanings_fixture(owner_forms["word"]["forms"]["pos"][0]["pos_id"].clone());
    let (status, owner_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{owner_entry_id}/steps/meanings"),
        &owner,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": owner_forms["word"]["revision"],
            "intent": "complete",
            "content": owner_meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{owner_saved}");
    confirm_audio(&state, &owner, &owner_saved).await;
    let owner_publish_body = json!({
        "schema_version": 3,
        "base_revision": owner_saved["word"]["revision"]
    });
    let publish_key = Uuid::now_v7();
    let (status, owner_warning) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{owner_entry_id}/publications"),
        &owner,
        Some(publish_key),
        Some(owner_publish_body.clone()),
    )
    .await;
    // 对方已发布 → 词面全员可见，发布警告照常；亮出的必须只有已发布内容。
    assert_eq!(status, StatusCode::CONFLICT, "{owner_warning}");
    assert_eq!(
        owner_warning["code"], "surface_match_acknowledgement_required",
        "{owner_warning}"
    );
    // content_scope 是行级判别（status 是词条级 lifecycle，两者不可互替）。
    // 放开后 outsider 词条的已发布行与其草稿工作区行都会亮给 owner——这里同时钉住
    // 两种 scope 都在，以及命中确实指向 outsider 那条词条而非张冠李戴。
    let owner_items = owner_warning["meta"]["surface_match_page"]["items"]
        .as_array()
        .expect("发布警告应带命中项");
    assert!(
        owner_items
            .iter()
            .all(|item| item["match"]["entry_id"] == outsider_entry_id),
        "命中应全部指向 outsider 的词条：{owner_warning}"
    );
    for scope in ["current_publication", "draft"] {
        assert!(
            owner_items
                .iter()
                .any(|item| item["match"]["content_scope"] == scope),
            "发布警告应亮出 {scope} 行：{owner_warning}"
        );
    }
    // V3 不写 entry_headword_keys，同名多 active 发布由 surface policy 治理：
    // acknowledge 已发布词面后照常共存，过滤不改变这条既有语义。
    let mut confirmed_publish = owner_publish_body;
    confirmed_publish["confirmed_surface_match_token"] =
        owner_warning["meta"]["surface_match_page"]["surface_confirmation_token"].clone();
    let (status, owner_publish) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{owner_entry_id}/publications"),
        &owner,
        Some(publish_key),
        Some(confirmed_publish),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{owner_publish}");
}

/// 入站关系预览对所有管理员亮出草稿来源（2026-09-08 口径）。
///
/// 末段的「发布后两边各恰一条」是去重条件的守护断言：草稿分支放开后，发布分支
/// 仍要在存在对应草稿行时让位，既不能双出也不能双失明。
#[sqlx::test]
async fn inbound_relation_previews_show_other_admins_draft_sources(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let publisher_id = seed_admin(&pool).await;
    let publisher = token(&state, publisher_id);
    let referrer_id = seed_admin(&pool).await;
    let referrer = token(&state, referrer_id);
    let outsider_id = seed_admin(&pool).await;
    let outsider = token(&state, outsider_id);

    // publisher 发布目标词条 P（harbour）。
    let target_forms = create_v3_with_complete_forms(&state, &pool, &publisher).await;
    let target_id = target_forms["word"]["id"].as_str().unwrap();
    let target_meanings =
        complete_v3_meanings_fixture(target_forms["word"]["forms"]["pos"][0]["pos_id"].clone());
    let (status, target_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{target_id}/steps/meanings"),
        &publisher,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": target_forms["word"]["revision"],
            "intent": "complete",
            "content": target_meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{target_saved}");
    confirm_audio(&state, &publisher, &target_saved).await;
    let (status, target_published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{target_id}/publications"),
        &publisher,
        Some(Uuid::now_v7()),
        Some(json!({
            "schema_version": 3,
            "base_revision": target_saved["word"]["revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_sense_id = target_published["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();

    // referrer 的未发布草稿引用 P。
    let (status, referrer_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &referrer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "dockyard"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{referrer_detection}");
    let (status, referrer_created) = historical_word(
        &state,
        &referrer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": referrer_detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{referrer_created}");
    let referrer_entry_id = referrer_created["word"]["id"].as_str().unwrap();
    let (_, referrer_forms) = save_publishable_forms(
        &state,
        &referrer,
        referrer_entry_id,
        1,
        "complete",
        complete_v3_forms_fixture(),
    )
    .await;
    let mut referrer_meanings =
        complete_v3_meanings_fixture(referrer_forms["word"]["forms"]["pos"][0]["pos_id"].clone());
    referrer_meanings["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(),
        "relation": "synonym",
        "target_word_id": target_id,
        "target_sense_id": target_sense_id,
        "score": "88.00"
    }]);
    let (status, referrer_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{referrer_entry_id}/steps/meanings"),
        &referrer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": referrer_forms["word"]["revision"],
            "intent": "complete",
            "content": referrer_meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{referrer_saved}");

    let detect_body = json!({
        "schema_version": 3,
        "language": "en",
        "kind": "word",
        "surface": "harbour"
    });
    let context_for = |detection: &Value, entry_id: &str| -> Value {
        detection["surface_match_page"]["matched_entry_contexts"]
            .as_array()
            .unwrap_or_else(|| panic!("检测应携带命中上下文：{detection}"))
            .iter()
            .find(|context| context["entry_id"] == entry_id)
            .unwrap_or_else(|| panic!("检测应命中目标词条：{detection}"))
            .clone()
    };

    // 外人检测命中 P：入站预览同样亮出 referrer 的未发布草稿。
    let (status, outsider_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &outsider,
        None,
        Some(detect_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outsider_detection}");
    let outsider_context = context_for(&outsider_detection, target_id);
    assert!(
        outsider_context["inbound_relations"]["previews"]
            .as_array()
            .is_some_and(|previews| previews.iter().any(|preview| {
                preview["source_entry_id"] == referrer_entry_id
                    && preview["source_status"] == "draft"
            })),
        "别人的草稿引用同样进入站预览：{outsider_context}"
    );

    // 创建者自己检测：看到的与外人一致（防止改成「谁都看不见」而全绿）。
    let (status, referrer_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &referrer,
        None,
        Some(detect_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{referrer_detection}");
    let referrer_context = context_for(&referrer_detection, target_id);
    assert!(
        referrer_context["inbound_relations"]["previews"]
            .as_array()
            .is_some_and(|previews| previews.iter().any(|preview| {
                preview["source_entry_id"] == referrer_entry_id
                    && preview["source_status"] == "draft"
            })),
        "创建者应看到自己草稿的引用：{referrer_context}"
    );

    // referrer 发布引用词条后：外人经发布分支看到引用（钉死去重条件不双失明），
    // 创建者经草稿分支看到，两边各恰一条。
    confirm_audio(&state, &referrer, &referrer_saved).await;
    let (status, referrer_published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{referrer_entry_id}/publications"),
        &referrer,
        Some(Uuid::now_v7()),
        Some(json!({
            "schema_version": 3,
            "base_revision": referrer_saved["word"]["revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{referrer_published}");
    for (label, bearer) in [("外人", &outsider), ("创建者", &referrer)] {
        let (status, detection) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/detections"),
            bearer,
            None,
            Some(detect_body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detection}");
        let context = context_for(&detection, target_id);
        let previews = context["inbound_relations"]["previews"]
            .as_array()
            .unwrap_or_else(|| panic!("发布后的引用对{label}应可见：{context}"))
            .iter()
            .filter(|preview| preview["source_entry_id"] == referrer_entry_id)
            .count();
        assert_eq!(previews, 1, "{label}应恰好看到一条已发布引用：{context}");
    }
}

#[sqlx::test]
async fn v3_historical_entry_http_edit_read_validate_and_native_publish(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_word(&pool, "harbour").await;

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "harbour"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert_eq!(detection["schema_version"], 3);
    assert_eq!(detection["normalized_surface"], "harbour");
    assert_eq!(detection["requires_acknowledgement"], false);

    let create_body = json!({
        "schema_version": 3,
        "detection_id": detection["detection_id"],
        "kind": "word"
    });
    let create_key = Uuid::now_v7();
    let (status, created) = historical_word(&state, &bearer, create_key, create_body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["word"]["schema_version"], 3);
    assert_eq!(created["word"]["revision"], 1);
    assert_eq!(
        created["word"]["capabilities"]["publication"],
        json!({"mode": "native"})
    );
    assert!(created["word"].get("headwords").is_none());
    assert!(created["word"].get("compatibility").is_none());
    let entry_id = created["word"]["id"].as_str().unwrap();
    let entry_uuid = Uuid::parse_str(entry_id).unwrap();

    let (status, replayed) =
        historical_word(&state, &bearer, create_key, create_body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{replayed}");
    assert_eq!(replayed["word"]["id"], entry_id);

    let mut conflicting_create = create_body;
    conflicting_create["detection_id"] = json!(Uuid::now_v7());
    let (status, conflict) = historical_word(&state, &bearer, create_key, conflicting_create).await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["code"], "idempotency_conflict");

    let forms = audio_forms(&state, entry_id, complete_v3_forms_fixture()).await;
    let (impact, saved) =
        save_v3_forms_after_impact(&state, &bearer, entry_id, 1, "complete", forms).await;
    assert_eq!(impact["schema_version"], 3);
    assert_eq!(impact["requires_confirmation"], false);
    assert_eq!(impact["affected"], json!([]));
    assert_eq!(saved["word"]["revision"], 2);
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["form_groups"][0]["members"][0]["form_id"],
        saved["word"]["forms"]["pos"][0]["forms"][0]["id"]
    );
    assert_eq!(
        saved["word"]["presentation"]["matched_surfaces"],
        json!(["harbour", "harbor"])
    );

    let stale_forms = saved["word"]["forms"].clone();
    let (status, _, stale) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "save",
            "content": stale_forms
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["code"], "revision_conflict");

    let (status, meanings_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "complete",
            "content": complete_v3_meanings_fixture(
                saved["word"]["forms"]["pos"][0]["pos_id"].clone()
            )
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_saved}");
    assert_eq!(meanings_saved["word"]["revision"], 3);

    let (status, validation) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/validate"),
        &bearer,
        None,
        Some(json!({"schema_version": 3, "base_revision": 3})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validation}");
    assert_eq!(validation["valid"], true);

    let (status, fetched) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["word"]["schema_version"], 3);
    assert_eq!(fetched["word"]["revision"], 3);

    let (status, list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20&q=harbour"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["words"].as_array().unwrap().len(), 1);
    assert_eq!(list["words"][0]["schema_version"], 3);
    assert_eq!(
        list["words"][0]["presentation"],
        saved["word"]["presentation"]
    );
    assert_eq!(
        list["words"][0]["dialects"],
        json!(["uk", "us"]),
        "变化组 distinguish → 列表方言摘要为英美：{list}"
    );

    let read_disabled_state = state
        .clone()
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::default());
    let (status, v2_only_list) = call(
        &read_disabled_state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v2_only_list}");
    assert!(v2_only_list["words"].as_array().unwrap().is_empty());

    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        r#"
        SELECT
          (SELECT count(*) FROM lexicon.v3_form_groups WHERE entry_id = $1),
          (SELECT count(*) FROM lexicon.v3_concrete_forms WHERE entry_id = $1),
          (SELECT count(*) FROM lexicon.v3_group_memberships WHERE entry_id = $1),
          (SELECT count(*) FROM lexicon.v3_form_variants WHERE entry_id = $1),
          (SELECT count(*) FROM lexicon.v3_pronunciations WHERE entry_id = $1)
        "#,
    )
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 2, 2, 4, 4));
    let surface_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.surface_sources WHERE entry_id = $1 AND content_schema_version = 3 AND is_deleted = FALSE",
    )
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        surface_rows, 4,
        "两个 concrete forms 各有四条当前有效的显式 uk/us surface"
    );
    let retired_create_surfaces: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.surface_sources WHERE entry_id = $1 AND content_schema_version = 3 AND is_deleted = TRUE",
    )
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retired_create_surfaces, 2,
        "create-time dictionary suggestion surfaces must remain auditable tombstones after replacement"
    );

    confirm_audio(&state, &bearer, &meanings_saved).await;
    let publish_key = Uuid::now_v7();
    let publish_body = json!({"schema_version": 3, "base_revision": 3});
    let (status, published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        Some(publish_key),
        Some(publish_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    assert_eq!(published["word"]["schema_version"], 3);
    assert_eq!(published["word"]["status"], "published");
    assert_eq!(published["word"]["published_revision"], 3);
    assert!(published["word"].get("compatibility").is_none());

    let (publication_count, publication_schema, current_publication_id): (i64, i16, Uuid) =
        sqlx::query_as(
            r#"
            SELECT
              (SELECT count(*) FROM lexicon.entry_publications WHERE entry_id = entry.id),
              publication.content_schema_version,
              entry.current_publication_id
            FROM lexicon.entries entry
            JOIN lexicon.entry_publications publication
              ON publication.id = entry.current_publication_id
            WHERE entry.id = $1
            "#,
        )
        .bind(entry_uuid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(publication_count, 1);
    assert_eq!(publication_schema, 3);
    assert_eq!(
        published["word"]["published_revision"],
        published["word"]["revision"]
    );

    let current_surface_rows: i64 = sqlx::query_scalar(
        r#"
        SELECT count(*)
        FROM lexicon.surface_sources
        WHERE entry_id = $1
          AND content_scope = 'current_publication'
          AND publication_id = $2
          AND content_schema_version = 3
          AND is_deleted = FALSE
        "#,
    )
    .bind(entry_uuid)
    .bind(current_publication_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(current_surface_rows, 4);

    let (status, replayed_publish) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        Some(publish_key),
        Some(publish_body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replayed_publish}");
    assert_eq!(
        replayed_publish["word"]["published_revision"],
        published["word"]["published_revision"]
    );
    let publication_count_after_replay: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publications WHERE entry_id = $1")
            .bind(entry_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(publication_count_after_replay, 1);

    let (status, edited_again) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": published["word"]["revision"],
            "intent": "complete",
            "content": meanings_saved["word"]["meanings"]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "创建第二版 native 草稿失败：{edited_again}"
    );
    confirm_audio(&state, &bearer, &edited_again).await;
    let second_publish_body = json!({
        "schema_version": 3,
        "base_revision": edited_again["word"]["revision"]
    });
    let (status, second_published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(second_publish_body),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "第二版 native publication 发布失败：{second_published}"
    );
    let publications: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM lexicon.entry_publications WHERE entry_id = $1 ORDER BY publication_number",
    )
    .bind(entry_uuid)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(publications.len(), 2);
    assert_eq!(publications[0], current_publication_id);
    let second_publication_id = publications[1];

    let (status, history) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["publications"].as_array().unwrap().len(), 2);
    assert_eq!(history["publications"][0]["schema_version"], 3);
    assert_eq!(history["publications"][0]["is_current"], true);

    let (status, published_list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20&q=harbour"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published_list}");
    assert_eq!(published_list["words"][0]["status"], "published");
    let (status, stats) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/stats"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total"], 1);
    let (status, related) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/related-search?q=harbour&kind=word&match_mode=exact&page_size=20"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{related}");
    assert_eq!(related["results"][0]["entry_id"], entry_id, "{related}");

    let mut lifecycle_revision = second_published["word"]["lifecycle_revision"]
        .as_i64()
        .unwrap();
    for publication_id in [current_publication_id, second_publication_id] {
        let (status, activated) = rollback_v3_history(
            &state,
            &bearer,
            entry_uuid,
            publication_id,
            second_published["word"]["revision"].as_i64().unwrap(),
            lifecycle_revision,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "历史内容重新发布失败：{activated}"
        );
        lifecycle_revision += 1;
        assert_eq!(activated["word"]["lifecycle_revision"], lifecycle_revision);
        let current: Uuid =
            sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
                .bind(entry_uuid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_ne!(current, publication_id);
        let source: Uuid = sqlx::query_scalar(
            "SELECT rollback_of_publication_id FROM lexicon.entry_publications WHERE id=$1",
        )
        .bind(current)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(source, publication_id);
        assert_eq!(
            live_surface_publication_ids(&pool, entry_uuid).await,
            vec![current]
        );
    }

    let (status, archived) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/archive"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({
            "base_revision": second_published["word"]["revision"],
            "base_lifecycle_revision": lifecycle_revision
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["word"]["status"], "archived");
    lifecycle_revision += 1;
    let (status, restored) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/restore"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({"restore_as":"draft",
            "base_revision": second_published["word"]["revision"],
            "base_lifecycle_revision": lifecycle_revision
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["word"]["status"], "draft");
    assert_eq!(
        restored["word"]["lifecycle_revision"],
        lifecycle_revision + 1
    );
    let current_after_restore: Option<Uuid> =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(entry_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(current_after_restore.is_none());
    assert!(
        live_surface_publication_ids(&pool, entry_uuid)
            .await
            .is_empty()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM lexicon.entry_publications WHERE entry_id=$1"
        )
        .bind(entry_uuid)
        .fetch_one(&pool)
        .await
        .unwrap(),
        4
    );
}

#[sqlx::test]
async fn v3_projection_flag_blocks_every_projection_dependent_write_without_mutation(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let enabled = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&enabled, admin_id);
    let word = create_v3_with_complete_forms(&enabled, &pool, &bearer).await;
    let entry_id = word["word"]["id"].as_str().unwrap();
    let revision = word["word"]["revision"].as_i64().unwrap();
    let projection_disabled =
        enabled
            .clone()
            .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags {
                projection: false,
                ..SmartLexiconV3Flags::all_enabled()
            });

    for (method, path, idempotency_key, body) in [
        (
            Method::PUT,
            format!("{ROOT}/entries/{entry_id}/steps/forms"),
            None,
            json!({
                "schema_version": 3,
                "base_revision": revision,
                "intent": "complete",
                "content": word["word"]["forms"]
            }),
        ),
        (
            Method::PUT,
            format!("{ROOT}/entries/{entry_id}/steps/meanings"),
            None,
            json!({
                "schema_version": 3,
                "base_revision": revision,
                "intent": "complete",
                "content": complete_v3_meanings_fixture(
                    word["word"]["forms"]["pos"][0]["pos_id"].clone()
                )
            }),
        ),
        (
            Method::POST,
            format!("{ROOT}/entries/{entry_id}/publications"),
            Some(Uuid::now_v7()),
            json!({"schema_version": 3, "base_revision": revision}),
        ),
    ] {
        let (status, _, problem) = call_problem(
            &projection_disabled,
            method,
            &path,
            &bearer,
            idempotency_key,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{problem}");
        assert_eq!(problem["code"], "smart_lexicon_v3_storage_unavailable");
    }

    let stored_revision: i64 =
        sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id = $1")
            .bind(Uuid::parse_str(entry_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_revision, revision);

    let (status, detection) = call(
        &enabled,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "harbour"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let mut create_body = json!({
        "schema_version": 3,
        "detection_id": detection["detection_id"],
        "kind": "word"
    });
    if let Some(token) = detection["surface_match_page"]["surface_confirmation_token"].as_str() {
        create_body["confirmed_surface_match_token"] = json!(token);
    }
    let entries_before: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entries")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (status, _, problem) = call_problem(
        &projection_disabled,
        Method::POST,
        &format!("{ROOT}/entries"),
        &bearer,
        Some(Uuid::now_v7()),
        create_body,
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{problem}");
    assert_eq!(problem["code"], "capability_unavailable");
    let entries_after: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(entries_after, entries_before);
}

#[sqlx::test]
async fn v3_forms_projection_retains_tombstones_and_emits_one_replay_event(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let word = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = Uuid::parse_str(word["word"]["id"].as_str().unwrap()).unwrap();
    let mut proposed = word["word"]["forms"].clone();
    let removed_variant_ids = vec![
        Uuid::parse_str(
            proposed["pos"][0]["forms"][1]["regional_variants"]["uk"]["id"]
                .as_str()
                .unwrap(),
        )
        .unwrap(),
        Uuid::parse_str(
            proposed["pos"][0]["forms"][1]["regional_variants"]["us"]["id"]
                .as_str()
                .unwrap(),
        )
        .unwrap(),
    ];
    proposed["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    proposed["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .remove(1);

    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": word["word"]["revision"],
            "content": proposed
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_eq!(impact["requires_confirmation"], false);
    assert_eq!(impact["affected"], json!([]));
    assert!(impact.get("confirmation_token").is_none(), "{impact}");
    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": word["word"]["revision"],
            "intent": "complete",
            "content": proposed
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["word"]["revision"], 3);

    let (active_removed, retired_removed): (i64, i64) = sqlx::query_as(
        r#"
        SELECT count(*) FILTER (WHERE is_deleted = FALSE),
               count(*) FILTER (WHERE is_deleted = TRUE)
        FROM lexicon.surface_sources
        WHERE entry_id = $1 AND source_node_id = ANY($2)
        "#,
    )
    .bind(entry_id)
    .bind(&removed_variant_ids)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((active_removed, retired_removed), (0, 2));
    let active_projection: (i64, i64, i64) = sqlx::query_as(
        r#"
        SELECT count(*), count(DISTINCT event_offset), min(source_revision)
        FROM lexicon.surface_sources
        WHERE entry_id = $1
          AND content_schema_version = 3
          AND content_scope = 'draft'
          AND is_deleted = FALSE
        "#,
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active_projection, (2, 1, 3));
    let event: Value = sqlx::query_scalar(
        r#"
        SELECT payload
        FROM platform.outbox_events
        WHERE aggregate_type = 'lexicon.surface_projection'
          AND aggregate_id = $1
          AND event_type = 'lexicon.surface_projection_replaced'
        ORDER BY occurred_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(event["content_schema_version"], 3);
    assert_eq!(event["source_revision"], 3);
    assert_eq!(event["source_count"], 2);
}

#[sqlx::test]
async fn v3_forms_impact_canonicalizes_unlinked_changes_without_confirmation(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let word = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = word["word"]["id"].as_str().unwrap();
    let base_revision = word["word"]["revision"].clone();
    let mut proposed = word["word"]["forms"].clone();

    proposed["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    proposed["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    proposed["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"] =
        json!("  Ｃａｎｏｎｉｃａｌ　Ｐｒｅｖｉｅｗ  ");

    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "content": proposed
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_eq!(impact["requires_confirmation"], false);
    assert_eq!(impact["affected"], json!([]));
    assert!(impact.get("surface_match_page").is_none(), "{impact}");
    assert!(impact.get("confirmation_token").is_none(), "{impact}");

    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "intent": "complete",
            "content": proposed
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"],
        "Canonical Preview"
    );
}

#[sqlx::test]
async fn v3_forms_impact_matches_every_meaning_node_actually_removed_by_save(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let target_forms = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let target_entry_id = target_forms["word"]["id"].clone();
    let target_pos_id = target_forms["word"]["forms"]["pos"][0]["pos_id"].clone();
    let target_meanings = complete_v3_meanings_fixture(target_pos_id);
    let target_sense_id = target_meanings["pos"][0]["senses"][0]["id"].clone();
    let (status, target_saved) = call(
        &state,
        Method::PUT,
        &format!(
            "{ROOT}/entries/{}/steps/meanings",
            target_entry_id.as_str().unwrap()
        ),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": target_forms["word"]["revision"],
            "intent": "complete",
            "content": target_meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{target_saved}");

    let source_forms = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let source_entry_id = source_forms["word"]["id"].as_str().unwrap().to_owned();
    let source_entry_uuid = Uuid::parse_str(&source_entry_id).unwrap();
    let source_pos_id = source_forms["word"]["forms"]["pos"][0]["pos_id"].clone();
    let mut source_meanings = complete_v3_meanings_fixture(source_pos_id);
    let source_sense_id = source_meanings["pos"][0]["senses"][0]["id"].clone();
    source_meanings["pos"][0]["senses"][0]["sentences"] = json!([{
        "id": Uuid::now_v7(),
        "level": "A1",
        "en_text": {
            "mode": "unified",
            "common": {
                "id": Uuid::now_v7(),
                "value": rich_text("It is a harbour."),
                "origin": "manual"
            }
        },
        "zh_text_id": Uuid::now_v7(),
        "zh_text": rich_text("这是一个港口。"),
        "links": [{
            "word_id": source_entry_uuid,
            "sense_id": source_sense_id,
            "role": "focus"
        }]
    }]);
    source_meanings["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(),
        "relation": "synonym",
        "target_word_id": target_entry_id,
        "target_sense_id": target_sense_id,
        "score": "95.00"
    }]);
    let (status, source_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{source_entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": source_forms["word"]["revision"],
            "intent": "complete",
            "content": source_meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{source_saved}");

    let before: Vec<(Uuid, String)> = sqlx::query_as(
        r#"
        SELECT id, node_type
        FROM lexicon.nodes
        WHERE entry_id = $1
          AND removed_from_draft_at IS NULL
          AND node_type = ANY($2)
        "#,
    )
    .bind(source_entry_uuid)
    .bind([
        "pos",
        "form_group",
        "group_membership",
        "concrete_form",
        "form_variant",
        "pronunciation",
        "sense_group",
        "grammar_structure",
        "text_variant",
        "sense",
        "definition",
        "sentence",
        "relation",
    ])
    .fetch_all(&pool)
    .await
    .unwrap();
    let sense_group_id = Uuid::parse_str(
        source_saved["word"]["meanings"]["sense_groups"][0]["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let proposed = json!({"pos": []});
    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{source_entry_id}/steps/forms/impact"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": source_saved["word"]["revision"],
            "content": proposed
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_eq!(impact["requires_confirmation"], true);

    let reported = impact["affected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                Uuid::parse_str(item["node_id"].as_str().unwrap()).unwrap(),
                item["node_type"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<HashSet<_>>();
    for required_type in [
        "grammar_structure",
        "text_variant",
        "sense",
        "definition",
        "sentence",
        "relation",
    ] {
        assert!(
            reported
                .iter()
                .any(|(_, node_type)| node_type == required_type),
            "impact must expose removed {required_type}: {impact}"
        );
    }

    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{source_entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": source_saved["word"]["revision"],
            "intent": "save",
            "confirmed_impact_token": impact["confirmation_token"],
            "content": proposed
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["word"]["meanings"]["pos"], json!([]));

    let active_after = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM lexicon.nodes WHERE entry_id = $1 AND removed_from_draft_at IS NULL",
    )
    .bind(source_entry_uuid)
    .fetch_all(&pool)
    .await
    .unwrap()
    .into_iter()
    .collect::<HashSet<_>>();
    let actually_removed = before
        .into_iter()
        .filter(|(id, _)| !active_after.contains(id))
        .map(|(id, node_type)| {
            let impact_type = match node_type.as_str() {
                "group_membership" => "membership",
                "concrete_form" => "form",
                "form_variant" => "variant",
                other => other,
            };
            (id, impact_type.to_owned())
        })
        .collect::<HashSet<_>>();
    assert_eq!(
        reported, actually_removed,
        "impact must equal the exact node set retired by the confirmed save"
    );
    assert!(active_after.contains(&sense_group_id));
    assert!(
        !reported.iter().any(|(id, _)| *id == sense_group_id),
        "top-level sense groups are retained and must not be reported as deleted"
    );
}

#[sqlx::test]
async fn v3_meanings_reject_read_only_and_invalid_complete_without_writing(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = saved["word"]["id"].as_str().unwrap();
    let entry_uuid = Uuid::parse_str(entry_id).unwrap();
    let pos_id = saved["word"]["forms"]["pos"][0]["pos_id"].clone();

    let mut sentence_content = complete_v3_meanings_fixture(pos_id.clone());
    let sense_id = sentence_content["pos"][0]["senses"][0]["id"].clone();
    let sentence = json!({
        "id": Uuid::now_v7(),
        "level": "A1",
        "en_text": {
            "mode": "unified",
            "common": {
                "id": Uuid::now_v7(),
                "value": rich_text("It is a harbour."),
                "origin": "manual"
            }
        },
        "zh_text_id": Uuid::now_v7(),
        "zh_text": rich_text("这是一个港口。"),
        "links": [{
            "word_id": entry_uuid,
            "sense_id": sense_id,
            "role": "focus"
        }]
    });
    let mut forged_sentence = sentence.clone();
    forged_sentence["associations"] = json!([]);
    forged_sentence["associations_state"] = json!("unresolved");
    sentence_content["pos"][0]["senses"][0]["sentences"] = json!([forged_sentence]);
    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "complete",
            "content": sentence_content
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "forbidden_v3_field"), "{problem}");

    let mut forged = complete_v3_meanings_fixture(pos_id.clone());
    forged["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(),
        "relation": "synonym",
        "pending_target_headword": "port",
        "target_headword": "forged",
        "target_gloss": "forged",
        "score": "50"
    }]);
    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "complete",
            "content": forged
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "forbidden_v3_field"), "{problem}");
    assert!(
        problem["field_issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|issue| issue["schema_version"] == 3)
    );

    let mut invalid = complete_v3_meanings_fixture(pos_id.clone());
    invalid["pos"][0]["senses"][0]["level"] = json!("Z9");
    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "complete",
            "content": invalid
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "level_invalid"), "{problem}");
    assert!(
        problem["field_issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|issue| issue["schema_version"] == 3)
    );

    let (status, current) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["word"]["revision"], 2);

    // 非主译文也进入同一份稳定节点清单，不能覆盖/吞掉同 ID 的词义节点。
    let mut colliding = complete_v3_meanings_fixture(pos_id.clone());
    let colliding_sense_id = colliding["pos"][0]["senses"][0]["id"].clone();
    let mut colliding_sentence = sentence.clone();
    colliding_sentence["links"][0]["sense_id"] = colliding_sense_id.clone();
    colliding_sentence["zh_translations"] = json!([
        {"id": colliding_sentence["zh_text_id"], "band": "balanced_fluency", "language": "zh", "content": rich_text("这是一个港口。")},
        {"id": colliding_sense_id, "band": "adapted_creation", "language": "zh", "content": rich_text("港口在这里。")}
    ]);
    colliding["pos"][0]["senses"][0]["sentences"] = json!([colliding_sentence]);
    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3, "base_revision": 2, "intent": "complete", "content": colliding
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "node_id_reused"), "{problem}");
    let senses: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.senses WHERE entry_id = $1")
        .bind(entry_uuid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(senses, 0, "节点冲突不能留下部分词义写入");

    let mut legal_content = complete_v3_meanings_fixture(pos_id);
    let mut legal_sentence = sentence;
    legal_sentence["links"][0]["sense_id"] = legal_content["pos"][0]["senses"][0]["id"].clone();
    legal_content["pos"][0]["senses"][0]["sentences"] = json!([legal_sentence]);
    let (status, complete) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "complete",
            "content": legal_content
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{complete}");
    assert_eq!(complete["word"]["revision"], 3);
    assert!(
        complete["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step == "meanings")
    );
    let sentence = &complete["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0];
    assert_eq!(sentence["associations"], json!([]));
    assert_eq!(sentence["associations_state"], "unresolved");
}

#[sqlx::test]
async fn v3_aggregate_node_limit_is_enforced_across_forms_and_meanings(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let saved = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = saved["word"]["id"].as_str().unwrap();

    // 词形 fixture 占 14 个节点（词性 1、组 1、组员 2、词形 2、变体 4、发音 4），加 1986 个语义区间正好 2000。
    let groups = (0..1_986)
        .map(|index| {
            json!({
                "id": Uuid::now_v7(),
                "name_zh": format!("词义 {index}"),
                "name_en": format!("sense {index}")
            })
        })
        .collect::<Vec<_>>();
    let (status, at_limit) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "save",
            "content": {"sense_groups": groups, "pos": []}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{at_limit}");
    assert_eq!(at_limit["word"]["revision"], 3);

    let mut over_limit_groups = at_limit["word"]["meanings"]["sense_groups"]
        .as_array()
        .unwrap()
        .clone();
    over_limit_groups.push(json!({
        "id": Uuid::now_v7(),
        "name_zh": "超限",
        "name_en": "over"
    }));
    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 3,
            "intent": "save",
            "content": {"sense_groups": over_limit_groups, "pos": []}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "content_limit_exceeded"), "{problem}");
    assert!(
        problem["field_issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|issue| issue["schema_version"] == 3)
    );

    let stored_revision: i64 =
        sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id = $1")
            .bind(Uuid::parse_str(entry_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_revision, 3, "超限请求不得产生部分写入");
}

#[sqlx::test]
async fn v3_detection_and_create_use_kaikki_forms_and_ipa_evidence(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_word(&pool, "child").await;
    let dataset_id: i64 =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status = 'active'")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.content_imports (
            dataset_id, input_sha256, source_locator, source_version,
            record_count, parser_version
        ) VALUES (
            $1, repeat('a', 64), 'https://kaikki.org/test-source',
            'enwiktionary-content-test', 1, 'forms-sounds-v1'
        )
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.entry_contents (
            dataset_id, source_key, normalized_term, pos, senses,
            forms, sounds, source_locator
        ) VALUES (
            $1, 'kaikki:child:noun:test', 'child', 'noun', '[]'::jsonb,
            $2, $3, 'https://kaikki.org/dictionary/English/meaning/c/ch/child.html'
        )
        "#,
    )
    .bind(dataset_id)
    .bind(json!([{"form": "children", "tags": ["plural"]}]))
    .bind(json!([{"ipa": "/tʃaɪld/"}]))
    .execute(&pool)
    .await
    .unwrap();

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "child"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert_eq!(
        detection["builtin_dictionary"]["coverage"]["forms"],
        "partial"
    );
    assert_eq!(
        detection["builtin_dictionary"]["coverage"]["pronunciations"],
        "partial"
    );
    assert_eq!(
        detection["builtin_dictionary"]["provenance"]["pronunciations"],
        json!({"name": "test", "version": "enwiktionary-content-test"})
    );
    assert_eq!(
        detection["builtin_dictionary"]["provenance"]["forms"],
        json!({"name": "test", "version": "enwiktionary-content-test"})
    );
    let suggestions = detection["builtin_dictionary"]["suggested_forms"]
        .as_array()
        .unwrap();
    assert_eq!(suggestions.len(), 2, "{suggestions:?}");
    assert_eq!(suggestions[0]["form_type"], "base");
    assert_eq!(
        suggestions[0]["regional_variants"]["common"]["pronunciations"][0]["dict_phonetic"],
        "/tʃaɪld/"
    );
    assert!(
        suggestions[0]["regional_variants"]["common"]["pronunciations"][0]
            .get("actual_pron")
            .is_none()
    );
    assert_eq!(suggestions[1]["form_type"], "plural");
    assert_eq!(
        suggestions[1]["regional_variants"]["common"]["spelling"],
        "children"
    );

    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let forms = created["word"]["forms"]["pos"][0]["forms"]
        .as_array()
        .unwrap();
    assert_eq!(forms.len(), 2, "{forms:?}");
    assert_eq!(forms[1]["form_type"], "plural");
    assert_eq!(
        forms[1]["regional_variants"]["common"]["spelling"],
        "children"
    );
    assert_eq!(
        forms[0]["regional_variants"]["common"]["pronunciations"][0]["dict_phonetic"],
        "/tʃaɪld/"
    );
    assert_eq!(
        forms[0]["regional_variants"]["common"]["pronunciations"][0]["actual_pron"],
        ""
    );
}

#[sqlx::test]
async fn v3_create_materializes_builtin_and_existing_pos_suggestions(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_word(&pool, "center").await;

    let (status, first_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "center"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_detection}");
    assert_eq!(first_detection["suggested_pos"], json!(["noun"]));
    assert_eq!(
        first_detection["builtin_dictionary"]["suggested_pos"],
        json!(["noun"])
    );

    let (status, first_created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": first_detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first_created}");
    assert_eq!(
        first_created["word"]["forms"]["pos"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(first_created["word"]["forms"]["pos"][0]["pos"], "noun");
    assert_eq!(
        first_created["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["common"]["spelling"],
        "center"
    );

    let first_entry_id = Uuid::parse_str(first_created["word"]["id"].as_str().unwrap()).unwrap();
    let mut first_forms = first_created["word"]["forms"].clone();
    let pronoun_pos_id = Uuid::now_v7();
    let pronoun_group_id = Uuid::now_v7();
    let pronoun_form_id = Uuid::now_v7();
    first_forms["pos"].as_array_mut().unwrap().push(json!({
        "pos_id": pronoun_pos_id,
        "pos": "pronoun",
        "forms": [{
            "id": pronoun_form_id,
            "form_type": "base",
            "regional_variants": {
                "mode": "common",
                "common": {
                    "id": Uuid::now_v7(),
                    "dialect": "common",
                    "spelling": "",
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "",
                        "actual_pron": "",
                        "style": "normal"
                    }]
                }
            }
        }],
        "form_groups": [{
            "id": pronoun_group_id,
            "is_regular": true,
            "scope": "general",
            "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
            "members": [{"id": Uuid::now_v7(), "form_id": pronoun_form_id}]
        }]
    }));
    let (status, first_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{first_entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "save",
            "content": first_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_saved}");

    let (status, duplicate_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "center"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{duplicate_detection}");
    assert_eq!(duplicate_detection["requires_acknowledgement"], true);
    assert_eq!(
        duplicate_detection["suggested_pos"],
        json!(["noun", "pronoun"])
    );
    assert_eq!(
        duplicate_detection["builtin_dictionary"]["suggested_pos"],
        json!(["noun"]),
        "existing-entry POS must not contaminate builtin provenance"
    );

    let duplicate_create = json!({
        "schema_version": 3,
        "detection_id": duplicate_detection["detection_id"],
        "kind": "word"
    });
    let (status, required) =
        historical_word(&state, &bearer, Uuid::now_v7(), duplicate_create.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{required}");
    let mut confirmed = duplicate_create;
    confirmed["confirmed_surface_match_token"] =
        required["meta"]["surface_match_page"]["surface_confirmation_token"].clone();
    let (status, second_created) =
        create_annotated_fixture(&state, &bearer, Uuid::now_v7(), confirmed).await;
    assert_eq!(status, StatusCode::CREATED, "{second_created}");
    let second_forms = &second_created["word"]["forms"];
    assert_eq!(
        second_forms["pos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pos| pos["pos"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["noun", "pronoun"]
    );
    let existing_only = &second_forms["pos"][1];
    assert_eq!(
        existing_only["forms"][0]["regional_variants"]["common"]["spelling"],
        ""
    );
    assert_eq!(
        existing_only["forms"][0]["regional_variants"]["common"]["pronunciations"][0]["dict_phonetic"],
        ""
    );
    assert_eq!(
        existing_only["forms"][0]["regional_variants"]["common"]["pronunciations"][0]["actual_pron"],
        ""
    );
    assert!(
        json_uuids(&first_saved["word"]["forms"]).is_disjoint(&json_uuids(second_forms)),
        "new entry must not reuse any existing forms node UUID"
    );

    let second_entry_id = Uuid::parse_str(second_created["word"]["id"].as_str().unwrap()).unwrap();
    let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        r#"
        SELECT
            (SELECT count(*) FROM lexicon.entry_pos WHERE entry_id = $1),
            (SELECT count(*) FROM lexicon.v3_form_groups WHERE entry_id = $1),
            (SELECT count(*) FROM lexicon.v3_concrete_forms WHERE entry_id = $1),
            (SELECT count(*) FROM lexicon.v3_group_memberships WHERE entry_id = $1),
            (SELECT count(*) FROM lexicon.v3_form_variants WHERE entry_id = $1),
            (SELECT count(*) FROM lexicon.v3_pronunciations WHERE entry_id = $1)
        "#,
    )
    .bind(second_entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (2, 2, 2, 2, 2, 2));

    let (status, read_back) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{second_entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read_back}");
    assert_eq!(read_back["word"]["forms"], *second_forms);
}

#[sqlx::test]
async fn list_keeps_creator_and_reports_last_updater_after_save_publish_and_archive(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let creator = seed_admin(&pool).await;
    let updater = seed_admin(&pool).await;
    sqlx::query("UPDATE admins SET display_name = '词库更新管理员' WHERE id = $1")
        .bind(updater)
        .execute(&pool)
        .await
        .unwrap();
    let creator_token = token(&state, creator);
    let updater_token = token(&state, updater);
    let mut word = batch3_word(&state, &creator_token, "harbour").await;
    let entry_id = Uuid::parse_str(word["word"]["id"].as_str().unwrap()).unwrap();

    for (phase, expected_updater, expected_name, status_filter) in [
        ("created", creator, "词库测试管理员", "draft"),
        ("saved", updater, "词库更新管理员", "draft"),
        ("published", creator, "词库测试管理员", "published"),
        ("archived", updater, "词库更新管理员", "archived"),
    ] {
        match phase {
            "saved" => {
                let meanings = writable_v3_meanings(&word);
                word = save_v3_meanings(&state, &updater_token, &word, meanings).await;
            }
            "published" => {
                let (status, published) = publish_reviewed_v3(&state, &creator_token, &word).await;
                assert_eq!(status, StatusCode::CREATED, "{published}");
                word = published;
            }
            "archived" => archive_v3_entry(&state, &updater_token, &word).await,
            _ => {}
        }
        let (status, list) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries?status={status_filter}&created_by={creator}"),
            &creator_token,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{phase}: {list}");
        assert_eq!(list["page"]["total"], 1, "{phase}: {list}");
        let item = &list["words"][0];
        assert_eq!(item["id"], json!(entry_id), "{phase}");
        assert_eq!(item["created_by"], json!(creator), "{phase}");
        assert_eq!(item["created_by_name"], "词库测试管理员", "{phase}");
        assert_eq!(item["updated_by_name"], expected_name, "{phase}");
        let (stored_updater, stored_updated_at): (Uuid, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as(
                "SELECT updated_by_admin_id, updated_at FROM lexicon.entries WHERE id = $1",
            )
            .bind(entry_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored_updater, expected_updater, "{phase}");
        assert_eq!(item["updated_at"], json!(stored_updated_at), "{phase}");
    }
}

#[sqlx::test]
async fn list_filters_separate_headwords_and_creators_and_keep_totals(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let first = seed_admin(&pool).await;
    let second = seed_admin(&pool).await;
    sqlx::query("UPDATE admins SET display_name='shared-creator' WHERE id=ANY($1)")
        .bind(vec![first, second])
        .execute(&pool)
        .await
        .unwrap();
    let first_token = token(&state, first);
    let second_token = token(&state, second);
    let alpha = create_legacy_v3_empty_skeleton(&state, &first_token, "alpha").await;
    create_legacy_v3_empty_skeleton(&state, &first_token, "beta").await;
    create_legacy_v3_empty_skeleton(&state, &second_token, "alphabet").await;
    let reader = seed_admin_with_role(&pool, AdminRole::Admin).await;
    sqlx::query(
        "DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key<>'words.access'",
    )
    .bind(reader)
    .execute(&pool)
    .await
    .unwrap();
    let bearer = token(&state, reader);

    for (query, expected) in [
        ("q=shared-creator".to_owned(), 3),
        ("headword=shared-creator".to_owned(), 0),
        ("headword=alpha".to_owned(), 2),
        (format!("headword=alpha&created_by={first}"), 1),
        (format!("headword=beta&created_by={second}"), 0),
        (format!("created_by={first}"), 2),
        (
            format!("headword=alpha&created_by={first}&page=2&page_size=1"),
            1,
        ),
    ] {
        let (status, list) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries?{query}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{query}: {list}");
        assert_eq!(list["page"]["total"], expected, "{query}: {list}");
        if query.contains("page=2") {
            assert_eq!(list["words"], json!([]), "{list}");
        } else if query.starts_with("headword=alpha&created_by=") {
            assert_eq!(list["words"][0]["id"], alpha.to_string());
        }
    }
    sqlx::query("UPDATE admins SET status='disabled' WHERE id=$1")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
    let (status, creators) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/creators"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{creators}");
    let options = creators.as_array().unwrap();
    assert_eq!(options.len(), 2, "没有创建词条的管理员不出现在选项中");
    for id in [first, second] {
        let item = options
            .iter()
            .find(|item| item["id"] == id.to_string())
            .unwrap();
        assert_eq!(item, &json!({"id":id,"display_name":"shared-creator"}));
    }
    let (status, _) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?created_by=not-a-uuid"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1")
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/creators"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn v3_empty_draft_list_keeps_initial_name_and_matches_detection(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner = token(&state, seed_admin(&pool).await);
    let outsider = token(&state, seed_admin(&pool).await);
    let (_, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &owner,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"centre"})),
    )
    .await;
    let (status, created) = historical_word(
        &state,
        &owner,
        Uuid::now_v7(),
        json!({"schema_version":3,"kind":"word","detection_id":detection["detection_id"],
            "headwords":{"mode":"distinguish","uk":"centre","us":"center","source_dialect":"us"}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["word"]["id"].as_str().unwrap();
    let (status, saved) = call(&state, Method::PUT, &format!("{ROOT}/entries/{id}/steps/forms"), &owner, None,
        Some(json!({"schema_version":3,"base_revision":created["word"]["revision"],"intent":"save","content":{"pos":[]}}))).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["word"]["presentation"]["matched_surfaces"], json!([]));
    let (_, detected) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &outsider,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"center"})),
    )
    .await;
    assert_eq!(detected["existing_draft_id"], id);
    for spelling in ["centre", "center"] {
        let (status, list) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries?q={spelling}&status=draft"),
            &outsider,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(
            list["page"]["total"], 1,
            "检测提示的草稿必须能搜索找回：{list}"
        );
        assert_eq!(list["words"][0]["id"], id);
        assert_eq!(list["words"][0]["presentation"]["label"], "center / centre");
        assert_eq!(
            list["words"][0]["presentation"]["matched_surfaces"],
            json!([])
        );
        let (_, empty_page) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries?q={spelling}&page=2&page_size=20"),
            &outsider,
            None,
            None,
        )
        .await;
        assert_eq!(empty_page["words"], json!([]));
        assert_eq!(empty_page["page"]["total"], 1);
    }
    let (_, unrelated) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?q=unrelated"),
        &outsider,
        None,
        None,
    )
    .await;
    assert_eq!(unrelated["page"]["total"], 0);
}

#[sqlx::test]
async fn v3_create_not_found_without_existing_pos_stays_blank(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "no-suggestion-surface"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert_eq!(detection["builtin_dictionary"]["status"], "not_found");
    assert_eq!(detection["suggested_pos"], json!([]));

    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["word"]["forms"]["pos"], json!([]));
    let entry_id = Uuid::parse_str(created["word"]["id"].as_str().unwrap()).unwrap();
    let counts: (i64, i64) = sqlx::query_as(
        r#"
        SELECT
            (SELECT count(*) FROM lexicon.entry_pos WHERE entry_id = $1),
            (SELECT count(*) FROM lexicon.v3_concrete_forms WHERE entry_id = $1)
        "#,
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0));

    let (status, detail) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "空骨架必须仍可按 ID 编辑：{detail}");
    let (status, list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["words"].as_array().unwrap().len(),
        1,
        "无词形的草稿也必须可见：{list}"
    );
    assert_eq!(list["words"][0]["id"], entry_id.to_string());
    assert_eq!(
        list["words"][0]["presentation"]["label"],
        "no-suggestion-surface"
    );
    assert_eq!(list["page"]["total"], 1, "分页总数必须与主列表一致：{list}");
    let (status, stats) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/stats"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total"], 1, "统计必须包含可见的未完成草稿：{stats}");
}

#[sqlx::test]
async fn v3_phrase_detection_and_creation_use_native_aggregate(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let target_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, target_published) = publish_reviewed_v3(&state, &bearer, &target_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_entry_id = target_published["word"]["id"].as_str().unwrap();
    let target_entry_uuid = Uuid::parse_str(target_entry_id).unwrap();
    let target_publication_id: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(target_entry_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    let target_pos_id = target_published["word"]["forms"]["pos"][0]["pos_id"].clone();
    let target_form = &target_published["word"]["forms"]["pos"][0]["forms"][0];
    let target_form_id = target_form["id"].clone();
    let target_uk_variant_id = target_form["regional_variants"]["uk"]["id"].clone();
    let target_us_variant_id = target_form["regional_variants"]["us"]["id"].clone();
    let target_sense_id = target_published["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    let target_headword = target_published["word"]["presentation"]["label"].clone();
    let target_gloss = target_published["word"]["meanings"]["pos"][0]["senses"][0]["definitions"]
        [0]["content"]["text"]
        .clone();

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "phrase",
            "surface": "native phrase"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert_eq!(detection["request"]["kind"], "phrase");
    assert_eq!(detection["normalized_surface"], "native phrase");
    assert_eq!(detection["builtin_dictionary"]["status"], "not_found");

    let (status, created) = historical_word(&state, &bearer, Uuid::now_v7(), json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "phrase",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["word"]["schema_version"], 3);
    assert_eq!(created["word"]["kind"], "phrase");
    assert_eq!(created["word"]["forms"], json!({"pos": []}));
    let entry_id = created["word"]["id"].as_str().unwrap();
    let entry_uuid = Uuid::parse_str(entry_id).unwrap();

    let (status, read_back) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read_back}");
    assert_eq!(read_back["word"]["schema_version"], 3);
    assert_eq!(read_back["word"]["kind"], "phrase");

    seed_phrase_noun(&pool).await;
    let mut forms = phrase_forms_fixture("native phrase");
    let uk_component_id = Uuid::now_v7();
    let us_component_id = Uuid::now_v7();
    forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] = json!([{
        "id": uk_component_id,
        "state": "resolved",
        "literal": "native",
        "target_word_id": target_entry_id,
        "target_publication_id": target_publication_id,
        "target_pos_id": target_pos_id,
        "target_base_form_id": target_form_id,
        "target_sense_id": target_sense_id,
        "target_form_id": target_form_id,
        "target_variant_id": target_uk_variant_id,
        "target_dialect": "uk",
        "target_form_type": "base",
        "target_headword": target_headword,
        "target_gloss": target_gloss
    }]);
    forms["pos"][0]["forms"][0]["regional_variants"]["us"]["component_usages"] = json!([{
        "id": us_component_id,
        "state": "resolved",
        "literal": "phrase",
        "target_word_id": target_entry_id,
        "target_publication_id": target_publication_id,
        "target_pos_id": target_pos_id,
        "target_base_form_id": target_form_id,
        "target_sense_id": target_sense_id,
        "target_form_id": target_form_id,
        "target_variant_id": target_us_variant_id,
        "target_dialect": "us",
        "target_form_type": "base",
        "target_headword": target_headword,
        "target_gloss": target_gloss
    }]);
    let (_, forms_saved) =
        save_publishable_forms(&state, &bearer, entry_id, 1, "complete", forms).await;
    assert_eq!(forms_saved["word"]["kind"], "phrase");
    assert_eq!(
        forms_saved["word"]["presentation"]["matched_surfaces"],
        json!(["native phrase"])
    );
    assert_eq!(
        forms_saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["literal"],
        "native"
    );
    assert_eq!(
        forms_saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["us"]["component_usages"]
            [0]["literal"],
        "phrase"
    );

    let original_forms = forms_saved["word"]["forms"].clone();
    let mut compatibility_forms = original_forms.clone();
    for form in compatibility_forms["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
    {
        for dialect in ["uk", "us"] {
            form["regional_variants"][dialect]
                .as_object_mut()
                .unwrap()
                .remove("component_usages");
        }
    }
    let (_, compatibility_saved) = save_publishable_forms(
        &state,
        &bearer,
        entry_id,
        forms_saved["word"]["revision"].as_i64().unwrap(),
        "complete",
        compatibility_forms,
    )
    .await;
    assert_eq!(
        compatibility_saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["id"],
        uk_component_id.to_string(),
        "旧客户端缺少 component_usages 时必须保留具体方言侧配置"
    );
    assert_eq!(
        compatibility_saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["us"]["component_usages"]
            [0]["id"],
        us_component_id.to_string()
    );

    let mut explicit_clear = compatibility_saved["word"]["forms"].clone();
    for dialect in ["uk", "us"] {
        explicit_clear["pos"][0]["forms"][0]["regional_variants"][dialect]["component_usages"] =
            json!([]);
    }
    let (_, explicitly_cleared) = save_publishable_forms(
        &state,
        &bearer,
        entry_id,
        compatibility_saved["word"]["revision"].as_i64().unwrap(),
        "complete",
        explicit_clear,
    )
    .await;
    for dialect in ["uk", "us"] {
        assert_eq!(
            explicitly_cleared["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"][dialect]
                ["component_usages"],
            json!([]),
            "显式空数组必须主动清空成分用词"
        );
    }

    let (_, forms_saved) = save_publishable_forms(
        &state,
        &bearer,
        entry_id,
        explicitly_cleared["word"]["revision"].as_i64().unwrap(),
        "complete",
        original_forms,
    )
    .await;

    let stored_components: Vec<(String, Uuid, String)> = sqlx::query_as(
        r#"
        SELECT variant.dialect, component.id, component.literal
        FROM lexicon.v3_phrase_variant_component_usages component
        JOIN lexicon.v3_form_variants variant
          ON variant.id = component.form_variant_id
         AND variant.entry_id = component.entry_id
        WHERE component.entry_id = $1
        ORDER BY variant.dialect, component.ordinal
        "#,
    )
    .bind(entry_uuid)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored_components,
        vec![
            ("uk".to_owned(), uk_component_id, "native".to_owned()),
            ("us".to_owned(), us_component_id, "phrase".to_owned())
        ]
    );

    let projected_kinds: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT entry_kind
        FROM lexicon.surface_sources
        WHERE entry_id = $1
          AND content_schema_version = 3
          AND content_scope = 'draft'
          AND is_deleted = FALSE
        ORDER BY source_id, dialect_scope
        "#,
    )
    .bind(entry_uuid)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!projected_kinds.is_empty());
    assert!(projected_kinds.iter().all(|kind| kind == "phrase"));

    let (status, repeated_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "phrase",
            "surface": "native phrase"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repeated_detection}");
    assert!(
        repeated_detection["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["match_kind"] == "form_variant_v3"
                && item["match"]["entry_kind"] == "phrase")
    );

    let pos_id = forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone();
    let (status, meanings_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "complete",
            "content": phrase_meanings_fixture(pos_id)
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_saved}");
    assert_eq!(meanings_saved["word"]["kind"], "phrase");

    let mut target_meanings = target_published["word"]["meanings"].clone();
    target_meanings["pos"][0]["senses"][0]["definitions"][0]["content"] = rich_text("新港口");
    let target_saved = save_v3_meanings(&state, &bearer, &target_published, target_meanings).await;
    let (status, target_republished) = publish_reviewed_v3(&state, &bearer, &target_saved).await;
    assert_eq!(status, StatusCode::CREATED, "{target_republished}");
    let current_target_publication: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(target_entry_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_ne!(current_target_publication, target_publication_id);

    let (_, phrase_resaved) = save_publishable_forms(
        &state,
        &bearer,
        entry_id,
        meanings_saved["word"]["revision"].as_i64().unwrap(),
        "complete",
        meanings_saved["word"]["forms"].clone(),
    )
    .await;
    assert_eq!(
        phrase_resaved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["target_publication_id"],
        target_publication_id.to_string(),
        "目标发布 B 后来源 resave 仍必须锚定历史 A"
    );

    let mut target_lock = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM lexicon.entries WHERE id = $1 FOR UPDATE")
        .bind(target_entry_uuid)
        .execute(&mut *target_lock)
        .await
        .unwrap();
    let (locked_status, locked_publish) = publish_ready_v3(&state, &bearer, &phrase_resaved).await;
    assert_eq!(locked_status, StatusCode::CONFLICT, "{locked_publish}");
    assert_eq!(locked_publish["code"], "reference_conflict");
    target_lock.rollback().await.unwrap();

    sqlx::query(
        "UPDATE lexicon.entries SET archived_at = now(), archived_by_admin_id = $2 WHERE id = $1",
    )
    .bind(target_entry_uuid)
    .bind(admin_id)
    .execute(&pool)
    .await
    .unwrap();
    let (archived_status, archived_publish) =
        publish_ready_v3(&state, &bearer, &phrase_resaved).await;
    assert_eq!(archived_status, StatusCode::CONFLICT, "{archived_publish}");
    assert_eq!(archived_publish["code"], "reference_conflict");
    sqlx::query(
        "UPDATE lexicon.entries SET archived_at = NULL, archived_by_admin_id = NULL WHERE id = $1",
    )
    .bind(target_entry_uuid)
    .execute(&pool)
    .await
    .unwrap();

    confirm_audio(&state, &bearer, &phrase_resaved).await;
    let (status, published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({
            "schema_version": 3,
            "base_revision": phrase_resaved["word"]["revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    assert_eq!(published["word"]["kind"], "phrase");
    assert_eq!(published["word"]["status"], "published");

    assert_eq!(
        published["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["literal"],
        "native"
    );
    assert_eq!(
        published["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["us"]["component_usages"]
            [0]["literal"],
        "phrase"
    );
    assert_eq!(
        published["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["target_publication_id"],
        target_publication_id.to_string()
    );
    assert_eq!(
        published["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["target_variant_id"],
        target_uk_variant_id
    );
    assert_eq!(
        published["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["us"]["component_usages"]
            [0]["target_variant_id"],
        target_us_variant_id
    );
    let publication_id: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(entry_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    let published_component_nodes: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM lexicon.entry_publication_nodes
        WHERE publication_id = $1
          AND entry_id = $2
          AND node_type = 'phrase_component_usage'
        "#,
    )
    .bind(publication_id)
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(published_component_nodes, 2);
    let referenced_target_publications: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT target_publication_id
        FROM lexicon.entry_publication_sense_refs
        WHERE publication_id = $1
          AND reference_kind = 'phrase_component'
        ORDER BY source_node_id
        "#,
    )
    .bind(publication_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        referenced_target_publications,
        vec![target_publication_id, target_publication_id]
    );

    let published_surface_kinds: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT entry_kind
        FROM lexicon.surface_sources
        WHERE entry_id = $1
          AND content_schema_version = 3
          AND content_scope = 'current_publication'
          AND is_deleted = FALSE
        ORDER BY source_id, dialect_scope
        "#,
    )
    .bind(entry_uuid)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!published_surface_kinds.is_empty());
    assert!(published_surface_kinds.iter().all(|kind| kind == "phrase"));

    let (status, discovered) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "q": "native phrase", "match": "exact",
            "page_size": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{discovered}");
    let phrase_candidate = discovered["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["entry_id"] == entry_id)
        .expect("discovery must return the published phrase");
    assert_eq!(phrase_candidate["kind"], "phrase");
    let mut phrase_meanings = published["word"]["meanings"].clone();
    phrase_meanings["pos"][0]["senses"][0]["definitions"][0]["content"] = rich_text("短语新义");
    let phrase_saved = save_v3_meanings(&state, &bearer, &published, phrase_meanings).await;
    let (status, phrase_republished) = publish_reviewed_v3(&state, &bearer, &phrase_saved).await;
    assert_eq!(status, StatusCode::CREATED, "{phrase_republished}");
    let current_phrase_publication: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(entry_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_ne!(current_phrase_publication, publication_id);

    let published = phrase_republished;

    let (status, archived) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/archive"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({
            "base_revision": published["word"]["revision"],
            "base_lifecycle_revision": published["word"]["lifecycle_revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["word"]["schema_version"], 3);
    assert_eq!(archived["word"]["kind"], "phrase");
    assert_eq!(archived["word"]["status"], "archived");

    let (status, restored) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/restore"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({"restore_as":"draft",
            "base_revision": archived["word"]["revision"],
            "base_lifecycle_revision": archived["word"]["lifecycle_revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["word"]["schema_version"], 3);
    assert_eq!(restored["word"]["kind"], "phrase");
    assert_eq!(restored["word"]["status"], "draft");

    let (status, list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20&q=native%20phrase"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["words"][0]["kind"], "phrase");
    assert_eq!(
        list["words"][0]["presentation"]["matched_surfaces"],
        json!(["native phrase"])
    );
    assert_eq!(
        list["words"][0]["dialects"],
        json!(["uk", "us"]),
        "短语行同样按变化组 spelling_mode 聚合方言摘要：{list}"
    );
    }).await;
    assert_single_router(
        "v3_phrase_detection_and_creation_use_native_aggregate",
        router_stats,
    );
}

fn resolved_component_json(
    target: &Value,
    target_publication_id: Uuid,
    dialect: &str,
    literal: &str,
) -> Value {
    let pos = &target["word"]["forms"]["pos"][0];
    let form = &pos["forms"][0];
    json!({
        "id": Uuid::now_v7(),
        "state": "resolved",
        "literal": literal,
        "target_word_id": target["word"]["id"],
        "target_publication_id": target_publication_id,
        "target_pos_id": pos["pos_id"],
        "target_base_form_id": form["id"],
        "target_sense_id": target["word"]["meanings"]["pos"][0]["senses"][0]["id"],
        "target_form_id": form["id"],
        "target_variant_id": form["regional_variants"][dialect]["id"],
        "target_dialect": dialect,
        "target_form_type": "base",
        "target_headword": target["word"]["presentation"]["label"],
        "target_gloss": target["word"]["meanings"]["pos"][0]["senses"][0]["definitions"][0]
            ["content"]["text"]
    })
}

/// 造一条短语草稿：探测、创建，再把完整词形 fixture 的拼写改成短语本身。
/// 返回 entry_id 与尚未保存的词形内容，成分与保存意图由调用方决定。
async fn create_v3_phrase_draft(state: &AppState, bearer: &str, surface: &str) -> (String, Value) {
    let (status, detection) = call(
        state,
        Method::POST,
        &format!("{ROOT}/detections"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "phrase",
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let mut create_input = json!({
        "schema_version": 3,
        "detection_id": detection["detection_id"],
        "kind": "phrase"
    });
    if let Some(token) = detection["surface_match_page"]["surface_confirmation_token"].as_str() {
        create_input["confirmed_surface_match_token"] = json!(token);
    }
    let (status, created) = historical_word(state, bearer, Uuid::now_v7(), create_input).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entry_id = created["word"]["id"].as_str().unwrap().to_owned();
    seed_phrase_noun(&state.pool).await;
    (entry_id, phrase_forms_fixture(surface))
}

async fn create_published_v3_phrase(
    state: &AppState,
    pool: &PgPool,
    bearer: &str,
    surface: &str,
    uk_component_usages: Value,
) -> (Value, Uuid) {
    let meanings_saved = create_ready_v3_phrase(state, bearer, surface, uk_component_usages).await;
    let entry_id = meanings_saved["word"]["id"].as_str().unwrap();
    let (status, published) = publish_reviewed_v3(state, bearer, &meanings_saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let publication_id: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(Uuid::parse_str(entry_id).unwrap())
            .fetch_one(pool)
            .await
            .unwrap();
    (published, publication_id)
}

async fn create_ready_v3_phrase(
    state: &AppState,
    bearer: &str,
    surface: &str,
    uk_component_usages: Value,
) -> Value {
    let (entry_id, mut forms) = create_v3_phrase_draft(state, bearer, surface).await;
    forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] =
        uk_component_usages;
    complete_v3_phrase_draft(state, bearer, &entry_id, forms).await
}

async fn complete_v3_phrase_draft(
    state: &AppState,
    bearer: &str,
    entry_id: &str,
    forms: Value,
) -> Value {
    let forms = audio_forms(state, entry_id, forms).await;
    let (_, forms_saved) =
        save_publishable_forms(state, bearer, entry_id, 1, "complete", forms).await;
    let (status, meanings_saved) = call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "complete",
            "content":
                phrase_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone())
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_saved}");
    meanings_saved
}

#[sqlx::test]
async fn v3_form_phrase_components_reject_invalid_form_type_before_storage(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let target_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, target_published) = publish_reviewed_v3(&state, &bearer, &target_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_id = Uuid::parse_str(target_published["word"]["id"].as_str().unwrap()).unwrap();
    let publication_id = current_publication_id(&pool, target_id).await;
    let mut component = resolved_component_json(&target_published, publication_id, "uk", "native");
    component["target_form_type"] = json!("bad-code");
    let (entry_id, mut forms) =
        create_v3_phrase_draft(&state, &bearer, "invalid form component").await;
    forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] = json!([component]);

    for intent in ["save", "complete"] {
        let (status, rejected) = save_v3_forms_raw(
            &state,
            &bearer,
            &entry_id,
            json!({
                "schema_version": 3,
                "base_revision": 1,
                "intent": intent,
                "content": forms
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{intent}: {rejected}");
        assert_eq!(rejected["code"], "invalid_request_body", "{rejected}");
    }

    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(reloaded["word"]["revision"], 1, "{reloaded}");
}

#[sqlx::test]
async fn v3_sense_phrase_components_reject_invalid_form_type_before_storage(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let target_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, target_published) = publish_reviewed_v3(&state, &bearer, &target_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_id = Uuid::parse_str(target_published["word"]["id"].as_str().unwrap()).unwrap();
    let publication_id = current_publication_id(&pool, target_id).await;
    let component = resolved_component_json(&target_published, publication_id, "uk", "native");
    let saved = create_v3_phrase_with_sense_components(
        &state,
        &bearer,
        "invalid sense component",
        json!([component.clone()]),
    )
    .await;
    let entry_id = saved["word"]["id"].as_str().unwrap();
    let mut meanings = writable_v3_meanings(&saved);
    meanings["pos"][0]["senses"][0]["component_usages"][0]["target_form_type"] = json!("bad-code");

    for intent in ["save", "complete"] {
        let (status, rejected) = call(
            &state,
            Method::PUT,
            &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
            &bearer,
            None,
            Some(json!({
                "schema_version": 3,
                "base_revision": saved["word"]["revision"],
                "intent": intent,
                "content": meanings
            })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{intent}: {rejected}"
        );
        assert_eq!(rejected["code"], "validation_failed", "{rejected}");
        let issue = sense_component_issue(&rejected, "phrase_component_target_stale");
        assert_eq!(issue["node_id"], component["id"], "{rejected}");
        assert_eq!(issue["field"], "target", "{rejected}");
    }

    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(reloaded["word"]["revision"], saved["word"]["revision"]);
    assert_eq!(
        reloaded["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"],
        json!([component])
    );
}

#[sqlx::test]
async fn v3_phrase_components_may_target_phrases_with_cycle_and_depth_guards(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let word_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, word_published) = publish_reviewed_v3(&state, &bearer, &word_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{word_published}");
    let word_entry_id = word_published["word"]["id"].as_str().unwrap();
    let word_publication_id: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(Uuid::parse_str(word_entry_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();

    let (inner_phrase, inner_publication_id) = create_published_v3_phrase(
        &state,
        &pool,
        &bearer,
        "guard phrase",
        json!([resolved_component_json(
            &word_published,
            word_publication_id,
            "uk",
            "harbour"
        )]),
    )
    .await;
    let inner_entry_id = inner_phrase["word"]["id"].as_str().unwrap();

    let (status, resolved) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "q": "guard phrase", "match": "exact"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    let phrase_candidate = resolved["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["entry_id"] == inner_entry_id)
        .expect("selected-segments resolve must surface the published phrase");
    assert_eq!(phrase_candidate["kind"], "phrase");
    let candidate_forms = phrase_candidate["forms"].as_array().unwrap();
    assert_eq!(
        candidate_forms.len(),
        4,
        "词形清单应覆盖该词性下全部词形变体：{phrase_candidate}"
    );
    assert!(
        candidate_forms
            .iter()
            .all(|form| form["spelling"] == "guard phrase" && form["form_type"] == "base")
    );
    assert!(
        candidate_forms
            .iter()
            .any(|form| form["variant_id"] == phrase_candidate["matched_variant_id"])
    );

    let (status, word_resolved) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "q": "harbour", "match": "exact"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{word_resolved}");
    let word_candidate = word_resolved["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["entry_id"] == word_entry_id)
        .expect("selected-segments resolve must surface the published word");
    assert_eq!(word_candidate["kind"], "word");
    assert_eq!(word_candidate["forms"].as_array().unwrap().len(), 4);
    assert!(
        word_candidate["forms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|form| form["spelling"] == "harbor" && form["dialect"] == "us")
    );

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "phrase",
            "surface": "double phrase"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, outer_created) = historical_word(&state, &bearer, Uuid::now_v7(), json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "phrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{outer_created}");
    let outer_entry_id = outer_created["word"]["id"].as_str().unwrap();

    let mut cycle_forms = phrase_forms_fixture("double phrase");
    cycle_forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] = json!([{
        "id": Uuid::now_v7(),
        "state": "resolved",
        "literal": "double",
        "target_word_id": outer_entry_id,
        "target_publication_id": Uuid::now_v7(),
        "target_pos_id": Uuid::now_v7(),
        "target_base_form_id": Uuid::now_v7(),
        "target_sense_id": Uuid::now_v7(),
        "target_form_id": Uuid::now_v7(),
        "target_variant_id": Uuid::now_v7(),
        "target_dialect": "uk",
        "target_form_type": "base",
        "target_headword": "double phrase",
        "target_gloss": "自环"
    }]);
    let (status, cycle_rejected) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{outer_entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "content": cycle_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{cycle_rejected}");
    assert_eq!(cycle_rejected["field"], "component_usages");
    assert!(
        cycle_rejected["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("phrase itself"),
        "{cycle_rejected}"
    );

    let mut outer_forms = complete_v3_forms_fixture();
    outer_forms["pos"][0]["pos"] = json!(PHRASE_NOUN);
    for form in outer_forms["pos"][0]["forms"].as_array_mut().unwrap() {
        form["regional_variants"]["uk"]["spelling"] = json!("double phrase");
        form["regional_variants"]["us"]["spelling"] = json!("double phrase");
    }
    outer_forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] =
        json!([resolved_component_json(
            &inner_phrase,
            inner_publication_id,
            "uk",
            "guard phrase"
        )]);
    let (_, outer_forms_saved) =
        save_publishable_forms(&state, &bearer, outer_entry_id, 1, "complete", outer_forms).await;
    assert_eq!(
        outer_forms_saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["target_word_id"],
        json!(inner_entry_id),
        "短语成分应能锚定已发布短语目标"
    );
    let (status, outer_meanings) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{outer_entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": outer_forms_saved["word"]["revision"],
            "intent": "complete",
            "content": phrase_meanings_fixture(
                outer_forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone()
            )
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outer_meanings}");
    let (status, outer_published) = publish_reviewed_v3(&state, &bearer, &outer_meanings).await;
    assert_eq!(status, StatusCode::CREATED, "{outer_published}");
    let outer_publication_id: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
            .bind(Uuid::parse_str(outer_entry_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();

    let (status, third_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "phrase",
            "surface": "third phrase"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{third_detection}");
    let (status, third_created) = historical_word(&state, &bearer, Uuid::now_v7(), json!({
            "schema_version": 3,
            "detection_id": third_detection["detection_id"],
            "kind": "phrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{third_created}");
    let third_entry_id = third_created["word"]["id"].as_str().unwrap();
    let mut third_forms = phrase_forms_fixture("third phrase");
    third_forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] =
        json!([resolved_component_json(
            &outer_published,
            outer_publication_id,
            "uk",
            "double phrase"
        )]);
    let (status, depth_rejected) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{third_entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "content": third_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{depth_rejected}");
    assert_eq!(depth_rejected["field"], "component_usages");
    assert!(
        depth_rejected["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("another phrase"),
        "{depth_rejected}"
    );
    }).await;
    assert_single_router(
        "v3_phrase_components_may_target_phrases_with_cycle_and_depth_guards",
        router_stats,
    );
}

#[sqlx::test]
async fn v3_candidate_forms_carry_group_bases_for_cross_group_component_picks(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    // 目标词条改成两个同拼写原形各自成组、各带一条复数。候选按原形展开，所以「另一组的复数」
    // 落进候选清单时，配套的 base form 只能从词形自带的 base_form_ids 里取。
    let word_created = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let word_entry_id = word_created["word"]["id"].as_str().unwrap().to_owned();
    let mut forms = word_created["word"]["forms"].clone();
    let first_base_id = forms["pos"][0]["forms"][0]["id"].clone();
    let second_base_id = forms["pos"][0]["forms"][1]["id"].clone();
    let first_plural_id = Uuid::now_v7();
    let second_plural_id = Uuid::now_v7();
    let plural = |id: Uuid| {
        json!({
            "id": id,
            "form_type": "plural",
            "regional_variants": {
                "mode": "uk_us",
                "uk": {
                    "id": Uuid::now_v7(),
                    "dialect": "uk",
                    "spelling": "harbours",
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "/ˈhɑːbəz/",
                        "actual_pron": "hɑːbəz",
                        "style": "normal"
                    }]
                },
                "us": {
                    "id": Uuid::now_v7(),
                    "dialect": "us",
                    "spelling": "harbors",
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "/ˈhɑrbərz/",
                        "actual_pron": "hɑrbərz",
                        "style": "normal"
                    }]
                }
            }
        })
    };
    {
        let pos_forms = forms["pos"][0]["forms"].as_array_mut().unwrap();
        pos_forms.push(plural(first_plural_id));
        pos_forms.push(plural(second_plural_id));
    }
    forms["pos"][0]["form_groups"] = json!([{
        "id": Uuid::now_v7(),
        "is_regular": true,
        "scope": "general",
        "dialect_rules": {"spelling_mode": "distinguish", "phonetic_mode": "distinguish"},
        "members": [
            {"id": Uuid::now_v7(), "form_id": first_base_id},
            {"id": Uuid::now_v7(), "form_id": first_plural_id}
        ]
    }, {
        "id": Uuid::now_v7(),
        "is_regular": false,
        "scope": "general",
        "dialect_rules": {"spelling_mode": "distinguish", "phonetic_mode": "distinguish"},
        "members": [
            {"id": Uuid::now_v7(), "form_id": second_base_id},
            {"id": Uuid::now_v7(), "form_id": second_plural_id}
        ]
    }]);
    let (_, forms_saved) = save_publishable_forms(
        &state,
        &bearer,
        &word_entry_id,
        word_created["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    let meanings_saved = save_v3_meanings(
        &state,
        &bearer,
        &forms_saved,
        complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone()),
    )
    .await;
    let (status, word_published) = publish_reviewed_v3(&state, &bearer, &meanings_saved).await;
    assert_eq!(status, StatusCode::CREATED, "{word_published}");

    let (status, resolved) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "q": "harbour", "match": "exact"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    let candidate = resolved["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| {
            candidate["entry_id"] == json!(word_entry_id)
                && candidate["base_form_id"] == first_base_id
        })
        .expect("第一个原形应有自己的候选行");
    let cross_group_form = candidate["forms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|form| form["form_id"] == json!(second_plural_id) && form["dialect"] == "uk")
        .expect("候选词形清单应覆盖另一变化组的复数");
    assert_eq!(
        cross_group_form["base_form_ids"],
        json!([second_base_id]),
        "跨组词形要指回自己那组的原形：{candidate}"
    );

    let (phrase_entry_id, mut phrase_forms) =
        create_v3_phrase_draft(&state, &bearer, "harbour club").await;
    // 成分完全由 resolve 的候选载荷拼出，正是前端级联选择那一步手上的数据。
    let component = |base_form_id: &Value| {
        json!([{
            "id": Uuid::now_v7(),
            "state": "resolved",
            "literal": "harbours",
            "target_word_id": candidate["entry_id"],
            "target_publication_id": candidate["publication_id"],
            "target_pos_id": candidate["pos_id"],
            "target_base_form_id": base_form_id,
            "target_sense_id": candidate["senses"][0]["sense_id"],
            "target_form_id": cross_group_form["form_id"],
            "target_variant_id": cross_group_form["variant_id"],
            "target_dialect": cross_group_form["dialect"],
            "target_form_type": cross_group_form["form_type"],
            "target_headword": candidate["headword"],
            "target_gloss": candidate["senses"][0]["gloss"]
        }])
    };

    phrase_forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] =
        component(&candidate["base_form_id"]);
    let (status, rejected) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{phrase_entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "content": phrase_forms.clone()
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "沿用候选行的 base_form_id 会让 form 与 base 跨组：{rejected}"
    );
    assert_eq!(rejected["field"], "component_usages");

    // 换成词形自带的 base_form_ids 后保存必须通过（helper 内断言 200），再回读一次
    // 确认跨组成分原样落库。
    phrase_forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"] =
        component(&cross_group_form["base_form_ids"][0]);
    let (_, phrase_saved) = save_publishable_forms(
        &state,
        &bearer,
        &phrase_entry_id,
        1,
        "complete",
        phrase_forms,
    )
    .await;
    assert_eq!(
        phrase_saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"]
            [0]["target_base_form_id"],
        second_base_id,
        "跨组成分的 base 应原样回读：{phrase_saved}"
    );
}

/// 造一条词形已完成、首个 sense 带释义级成分的短语草稿。
async fn create_v3_phrase_with_sense_components(
    state: &AppState,
    bearer: &str,
    surface: &str,
    component_usages: Value,
) -> Value {
    let (entry_id, forms) = create_v3_phrase_draft(state, bearer, surface).await;
    let forms = audio_forms(state, &entry_id, forms).await;
    let (_, forms_saved) =
        save_publishable_forms(state, bearer, &entry_id, 1, "complete", forms).await;
    let mut meanings =
        phrase_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());
    meanings["pos"][0]["senses"][0]["component_usages"] = component_usages;
    save_v3_meanings(state, bearer, &forms_saved, meanings).await
}

async fn current_publication_id(pool: &PgPool, entry_id: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id = $1")
        .bind(entry_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn sense_component_rows(pool: &PgPool, entry_id: Uuid) -> Vec<(Uuid, Uuid, i16, String)> {
    sqlx::query_as(
        r#"
        SELECT id, sense_id, ordinal, literal
        FROM lexicon.v3_phrase_sense_component_usages
        WHERE entry_id = $1
        ORDER BY sense_id, ordinal
        "#,
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test]
async fn v3_sense_phrase_components_persist_publish_and_survive_forms_resave(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let target_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, target_published) = publish_reviewed_v3(&state, &bearer, &target_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_entry_uuid =
        Uuid::parse_str(target_published["word"]["id"].as_str().unwrap()).unwrap();
    let target_publication_id = current_publication_id(&pool, target_entry_uuid).await;
    let target_sense_uuid = Uuid::parse_str(
        target_published["word"]["meanings"]["pos"][0]["senses"][0]["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();

    let component =
        resolved_component_json(&target_published, target_publication_id, "uk", "native");
    let component_id = Uuid::parse_str(component["id"].as_str().unwrap()).unwrap();
    let saved = create_v3_phrase_with_sense_components(
        &state,
        &bearer,
        "native phrase",
        json!([component.clone()]),
    )
    .await;
    let entry_id = saved["word"]["id"].as_str().unwrap().to_owned();
    let entry_uuid = Uuid::parse_str(&entry_id).unwrap();
    let sense_uuid = Uuid::parse_str(
        saved["word"]["meanings"]["pos"][0]["senses"][0]["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["literal"],
        "native"
    );
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["component_usages"],
        json!([]),
        "释义级成分不得回流到词形变体：{saved}"
    );
    assert_eq!(
        sense_component_rows(&pool, entry_uuid).await,
        vec![(component_id, sense_uuid, 0, "native".to_owned())],
        "成分行必须以 sense 为 owner 落进释义级表"
    );
    let node: (String, String, Option<Uuid>, bool) = sqlx::query_as(
        r#"
        SELECT node_type, node_role, parent_node_id, removed_from_draft_at IS NULL
        FROM lexicon.nodes WHERE id = $1 AND entry_id = $2
        "#,
    )
    .bind(component_id)
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        node,
        (
            "phrase_component_usage".to_owned(),
            "meanings.phrase_component_usage".to_owned(),
            Some(sense_uuid),
            true
        )
    );

    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(
        reloaded["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["id"],
        component["id"],
        "GET 必须回显释义级成分"
    );

    let mut without_key = reloaded["word"]["meanings"].clone();
    without_key["pos"][0]["senses"][0]
        .as_object_mut()
        .unwrap()
        .remove("component_usages");
    let preserved = save_v3_meanings(&state, &bearer, &reloaded, without_key).await;
    assert_eq!(
        preserved["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["id"],
        component["id"],
        "缺键的旧客户端不得清空释义级成分"
    );

    let mut cleared_content = preserved["word"]["meanings"].clone();
    cleared_content["pos"][0]["senses"][0]["component_usages"] = json!([]);
    let cleared = save_v3_meanings(&state, &bearer, &preserved, cleared_content).await;
    assert!(
        cleared["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"].is_null(),
        "空成分列表序列化时省略：{cleared}"
    );
    assert!(
        sense_component_rows(&pool, entry_uuid).await.is_empty(),
        "显式空数组必须清空成分行"
    );
    let retired: bool = sqlx::query_scalar(
        "SELECT removed_from_draft_at IS NOT NULL FROM lexicon.nodes WHERE id = $1",
    )
    .bind(component_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(retired, "清空后成分节点必须退役");

    let mut restored_content = cleared["word"]["meanings"].clone();
    restored_content["pos"][0]["senses"][0]["component_usages"] = json!([component.clone()]);
    let restored = save_v3_meanings(&state, &bearer, &cleared, restored_content).await;
    assert_eq!(
        sense_component_rows(&pool, entry_uuid).await.len(),
        1,
        "同 id 重新勾选必须能复活成分节点"
    );

    let (_, forms_resaved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &entry_id,
        restored["word"]["revision"].as_i64().unwrap(),
        "complete",
        restored["word"]["forms"].clone(),
    )
    .await;
    assert_eq!(
        forms_resaved["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["id"],
        component["id"],
        "词形步重存不得丢掉释义级成分：{forms_resaved}"
    );
    assert_eq!(
        sense_component_rows(&pool, entry_uuid).await.len(),
        1,
        "词形步重存后成分行必须原样重建"
    );

    let (status, published) = publish_reviewed_v3(&state, &bearer, &forms_resaved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    assert_eq!(
        published["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["id"],
        component["id"],
        "发布响应必须仍带释义级成分：{published}"
    );
    let publication_id = current_publication_id(&pool, entry_uuid).await;
    let snapshot_components: Value = sqlx::query_scalar(
        "SELECT snapshot->'meanings'->'pos'->0->'senses'->0->'component_usages' FROM lexicon.entry_publications WHERE id = $1",
    )
    .bind(publication_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        snapshot_components[0]["id"], component["id"],
        "发布快照必须固化释义级成分，否则下游只能读到空"
    );
    let refs: Vec<(Uuid, Uuid)> = sqlx::query_as(
        r#"
        SELECT source_node_id, target_sense_id
        FROM lexicon.entry_publication_sense_refs
        WHERE publication_id = $1 AND reference_kind = 'phrase_component'
        "#,
    )
    .bind(publication_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(refs, vec![(component_id, target_sense_uuid)]);
    let published_component_nodes: i64 = sqlx::query_scalar(
        r#"
        SELECT count(*) FROM lexicon.entry_publication_nodes
        WHERE publication_id = $1 AND node_type = 'phrase_component_usage'
        "#,
    )
    .bind(publication_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(published_component_nodes, 1);

    let (status, discovered) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "q": "native phrase", "match": "exact",
            "page_size": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{discovered}");
    let phrase_candidate = discovered["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["entry_id"] == entry_id)
        .expect("discovery must return the published phrase");
    assert_eq!(
        phrase_candidate["component_usages"],
        json!([]),
        "候选级语义不变：仍是命中词形的成分，本例词形没有成分"
    );
    assert_eq!(
        phrase_candidate["senses"][0]["component_usages"][0]["id"], component["id"],
        "候选的 sense 行必须带出释义级成分：{phrase_candidate}"
    );
}

#[sqlx::test]
async fn v3_publish_with_bound_relations_keeps_sense_phrase_components(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let target_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, target_published) = publish_reviewed_v3(&state, &bearer, &target_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_entry_uuid =
        Uuid::parse_str(target_published["word"]["id"].as_str().unwrap()).unwrap();
    let target_publication_id = current_publication_id(&pool, target_entry_uuid).await;

    let component =
        resolved_component_json(&target_published, target_publication_id, "uk", "bound");
    let component_id = Uuid::parse_str(component["id"].as_str().unwrap()).unwrap();
    let saved = create_v3_phrase_with_sense_components(
        &state,
        &bearer,
        "bound phrase",
        json!([component.clone()]),
    )
    .await;
    let entry_uuid = Uuid::parse_str(saved["word"]["id"].as_str().unwrap()).unwrap();

    // 已绑定关联词发布应保留释义级成分；纯文本关联另有发布回归覆盖。
    let mut meanings = saved["word"]["meanings"].clone();
    meanings["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(),
        "relation": "synonym",
        "target_word_id": target_published["word"]["id"],
        "target_sense_id": target_published["word"]["meanings"]["pos"][0]["senses"][0]["id"],
        "score": "88.00"
    }]);
    let with_pending = save_v3_meanings(&state, &bearer, &saved, meanings).await;

    let (status, published) = publish_reviewed_v3(&state, &bearer, &with_pending).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "带绑定关联词的发布必须成功：{published}"
    );
    assert_eq!(
        published["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["id"],
        component["id"],
        "发布不得吞掉释义级成分：{published}"
    );
    assert_eq!(
        published["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0]["target_word_id"],
        target_published["word"]["id"],
        "绑定关联词应保留目标：{published}"
    );

    let publication_id = current_publication_id(&pool, entry_uuid).await;
    let published_component_nodes: i64 = sqlx::query_scalar(
        r#"
        SELECT count(*) FROM lexicon.entry_publication_nodes
        WHERE publication_id = $1 AND node_type = 'phrase_component_usage'
        "#,
    )
    .bind(publication_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(published_component_nodes, 1, "发布必须保留成分节点");
    let refs: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT source_node_id FROM lexicon.entry_publication_sense_refs
        WHERE publication_id = $1 AND reference_kind = 'phrase_component'
        "#,
    )
    .bind(publication_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(refs, vec![component_id]);
    assert_eq!(
        sense_component_rows(&pool, entry_uuid).await.len(),
        1,
        "发布后草稿侧成分行必须还在"
    );
    let projected: Value = sqlx::query_scalar(
        "SELECT meanings->'pos'->0->'senses'->0->'component_usages' FROM lexicon.entry_editor_projection WHERE entry_id = $1",
    )
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        projected[0]["id"], component["id"],
        "sync_canonical_meanings 覆盖投影时必须回填释义级成分"
    );
}

fn sense_component_issue<'a>(body: &'a Value, code: &str) -> &'a Value {
    body["field_issues"]
        .as_array()
        .unwrap_or_else(|| panic!("必须返回 node 级 issue：{body}"))
        .iter()
        .find(|issue| issue["code"] == code)
        .unwrap_or_else(|| panic!("缺少 {code}：{body}"))
}

/// 409 `inbound_reference_conflict` 的 Problem Details 里被点名的入站引用清单。
fn inbound_reference_conflict_items(problem: &Value) -> &[Value] {
    assert_eq!(problem["code"], "inbound_reference_conflict", "{problem}");
    problem["meta"]["inbound_references"]
        .as_array()
        .unwrap_or_else(|| panic!("meta.inbound_references 应为数组：{problem}"))
}

#[sqlx::test]
async fn v3_sense_phrase_component_issues_cover_the_closed_code_catalog(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let mut state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    state.interface_languages = tsz_rust::i18n::InterfaceLanguages::from_pairs(&[(
        "I18N_ADMIN_SUPPORTED_LOCALES".into(),
        "zh-Hans,zh-Hant,en-GB,en-US".into(),
    )])
    .unwrap();
    let ((), router_stats) = with_test_router(&state, async {
        let admin_id = seed_admin(&pool).await;
        let bearer = token(&state, admin_id);

        let word_draft =
            create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
                .await;
        let (status, word_published) = publish_reviewed_v3(&state, &bearer, &word_draft).await;
        assert_eq!(status, StatusCode::CREATED, "{word_published}");
        let word_entry_id = word_published["word"]["id"].as_str().unwrap().to_owned();
        let word_publication_id =
            current_publication_id(&pool, Uuid::parse_str(&word_entry_id).unwrap()).await;

        // phrase_component_not_allowed：非短语词条不得携带成分。
        let mut word_meanings = writable_v3_meanings(&word_published);
        word_meanings["pos"][0]["senses"][0]["component_usages"] = json!([{
            "id": Uuid::now_v7(),
            "state": "unresolved",
            "literal": "harbour"
        }]);
        let (status, not_allowed) = save_v3_meanings_raw(
            &state,
            &bearer,
            &word_entry_id,
            word_published["word"]["revision"].as_i64().unwrap(),
            word_meanings.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{not_allowed}");
        let issue = sense_component_issue(&not_allowed, "phrase_component_not_allowed");
        let localized = tsz_rust::router(state.clone())
            .oneshot(Request::builder().method(Method::PUT).uri(format!("{ROOT}/entries/{word_entry_id}/steps/meanings"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-TSZ-Voice-Versions", "v1").header("X-TSZ-Spelling-Markup", "v1")
                .header("X-TSZ-Sentence-Formatting", "v1").header("X-TSZ-Spelling-Speech", "v1")
                .header("X-TSZ-Phoneme-Speech", "v1").header("X-TSZ-Localization", "v1")
                .header(header::ACCEPT_LANGUAGE, "zh-Hant")
                .body(Body::from(json!({"schema_version":3,"base_revision":word_published["word"]["revision"],"intent":"complete","content":word_meanings}).to_string())).unwrap())
            .await.unwrap();
        assert_eq!(localized.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let localized: Value = serde_json::from_slice(&localized.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let localized_issue = sense_component_issue(&localized, "phrase_component_not_allowed");
        assert_eq!(localized_issue["message"], "成分用法僅適用於片語詞條");
        assert_eq!(localized_issue["node_id"], issue["node_id"]);
        assert_eq!(issue["step"], "meanings");
        assert_eq!(issue["field"], "component_usages");
        assert_eq!(
            issue["node_id"],
            word_published["word"]["meanings"]["pos"][0]["senses"][0]["id"]
        );
        assert_eq!(issue["node_location"]["node_role"], "meanings.sense");
        assert_eq!(
            issue["node_location"]["ancestor_node_ids"],
            json!([word_published["word"]["meanings"]["pos"][0]["pos_id"]])
        );

        // 套娃守卫的两个目标：成分挂在词形上的（存量口径）与挂在释义上的（新口径），
        // 都要能被「目标短语自身含成分」查出来。
        let (inner_phrase, inner_publication_id) = create_published_v3_phrase(
            &state,
            &pool,
            &bearer,
            "inner guard phrase",
            json!([resolved_component_json(
                &word_published,
                word_publication_id,
                "uk",
                "inner"
            )]),
        )
        .await;
        let (forms_nested_phrase, forms_nested_publication_id) = create_published_v3_phrase(
            &state,
            &pool,
            &bearer,
            "forms nested phrase",
            json!([resolved_component_json(
                &inner_phrase,
                inner_publication_id,
                "uk",
                "inner"
            )]),
        )
        .await;
        let sense_nested_draft = create_v3_phrase_with_sense_components(
            &state,
            &bearer,
            "sense nested phrase",
            json!([resolved_component_json(
                &inner_phrase,
                inner_publication_id,
                "uk",
                "inner"
            )]),
        )
        .await;
        let (status, sense_nested_phrase) =
            publish_reviewed_v3(&state, &bearer, &sense_nested_draft).await;
        assert_eq!(status, StatusCode::CREATED, "{sense_nested_phrase}");
        let sense_nested_publication_id = current_publication_id(
            &pool,
            Uuid::parse_str(sense_nested_phrase["word"]["id"].as_str().unwrap()).unwrap(),
        )
        .await;

        let (victim_entry_id, victim_forms) =
            create_v3_phrase_draft(&state, &bearer, "issue phrase").await;
        let (_, victim_forms_saved) = save_v3_forms_after_impact(
            &state,
            &bearer,
            &victim_entry_id,
            1,
            "complete",
            victim_forms,
        )
        .await;
        let victim_revision = victim_forms_saved["word"]["revision"].as_i64().unwrap();
        let victim_pos_id = victim_forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone();
        let base_meanings = phrase_meanings_fixture(victim_pos_id.clone());
        let victim_sense_id = base_meanings["pos"][0]["senses"][0]["id"].clone();
        let with_components = |usages: Value| {
            let mut meanings = base_meanings.clone();
            meanings["pos"][0]["senses"][0]["component_usages"] = usages;
            meanings
        };
        let reject = async |usages: Value| {
            let (status, body) = save_v3_meanings_raw(
                &state,
                &bearer,
                &victim_entry_id,
                victim_revision,
                with_components(usages),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
            body
        };

        // phrase_component_limit_exceeded
        let too_many = (0..101)
            .map(|index| {
                json!({
                    "id": Uuid::now_v7(),
                    "state": "unresolved",
                    "literal": format!("token{index}")
                })
            })
            .collect::<Vec<_>>();
        let limit = reject(json!(too_many)).await;
        let issue = sense_component_issue(&limit, "phrase_component_limit_exceeded");
        assert_eq!(issue["node_id"], victim_sense_id);
        assert_eq!(issue["field"], "component_usages");

        // phrase_component_literal_invalid
        let bad_literal_id = Uuid::now_v7();
        let literal_invalid = reject(json!([{
            "id": bad_literal_id,
            "state": "unresolved",
            "literal": " issue"
        }]))
        .await;
        let issue = sense_component_issue(&literal_invalid, "phrase_component_literal_invalid");
        assert_eq!(issue["node_id"], bad_literal_id.to_string());
        assert_eq!(issue["field"], "literal");
        assert_eq!(
            issue["node_location"]["node_role"],
            "meanings.phrase_component_usage"
        );
        assert_eq!(
            issue["node_location"]["ancestor_node_ids"],
            json!([victim_pos_id, victim_sense_id])
        );

        // phrase_component_self_target
        let mut self_target =
            resolved_component_json(&word_published, word_publication_id, "uk", "issue");
        self_target["target_word_id"] = json!(victim_entry_id);
        let self_rejected = reject(json!([self_target])).await;
        let issue = sense_component_issue(&self_rejected, "phrase_component_self_target");
        assert_eq!(issue["field"], "target");

        // phrase_component_target_unavailable
        let mut unavailable =
            resolved_component_json(&word_published, word_publication_id, "uk", "issue");
        unavailable["target_publication_id"] = json!(Uuid::now_v7());
        let unavailable_rejected = reject(json!([unavailable])).await;
        assert!(has_issue(
            &unavailable_rejected,
            "phrase_component_target_unavailable"
        ));

        // phrase_component_target_stale
        let mut stale =
            resolved_component_json(&word_published, word_publication_id, "uk", "issue");
        stale["target_gloss"] = json!("对不上的词义");
        let stale_rejected = reject(json!([stale])).await;
        assert!(has_issue(&stale_rejected, "phrase_component_target_stale"));

        // phrase_component_target_nested：目标短语的成分挂在词形侧
        let forms_nested = reject(json!([resolved_component_json(
            &forms_nested_phrase,
            forms_nested_publication_id,
            "uk",
            "issue"
        )]))
        .await;
        assert!(
            has_issue(&forms_nested, "phrase_component_target_nested"),
            "存量短语的成分还在 forms 上，套娃检测必须扫得到：{forms_nested}"
        );

        // phrase_component_target_nested：目标短语的成分挂在释义侧
        let sense_nested = reject(json!([resolved_component_json(
            &sense_nested_phrase,
            sense_nested_publication_id,
            "uk",
            "issue"
        )]))
        .await;
        assert!(
            has_issue(&sense_nested, "phrase_component_target_nested"),
            "释义级成分同样要参与套娃检测：{sense_nested}"
        );

        // 只套一层是允许的：目标短语的成分指向单词。
        let (status, accepted) = save_v3_meanings_raw(
            &state,
            &bearer,
            &victim_entry_id,
            victim_revision,
            with_components(json!([resolved_component_json(
                &inner_phrase,
                inner_publication_id,
                "uk",
                "issue"
            )])),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "短语→短语→单词必须放行：{accepted}");
    })
    .await;
    assert_single_router(
        "v3_sense_phrase_component_issues_cover_the_closed_code_catalog",
        router_stats,
    );
}

#[sqlx::test]
async fn v3_sense_phrase_component_refs_guard_target_sense_removal_and_restore(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    // 目标词准备两条词义，才谈得上「删掉被引用的那条」。
    let word_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let mut two_senses = writable_v3_meanings(&word_draft);
    let spare_sense = json!({
        "id": Uuid::now_v7(),
        "sub_pos": "N-COUNT",
        "level": "A1",
        "sense_group_id": two_senses["sense_groups"][0]["id"],
        "frequency": "100",
        "depends_on_context": false,
        "definitions": [{
            "definition_mode": "zh_definition",
            "id": Uuid::now_v7(),
            "content_id": Uuid::now_v7(),
            "level": "A1",
            "grammar_structure_id": two_senses["pos"][0]["grammar_structures"][0]["id"],
            "content": rich_text("备用词义")
        }],
        "sentences": [],
        "relations": []
    });
    two_senses["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(spare_sense);
    let word_saved = save_v3_meanings(&state, &bearer, &word_draft, two_senses).await;
    let (status, word_published) = publish_reviewed_v3(&state, &bearer, &word_saved).await;
    assert_eq!(status, StatusCode::CREATED, "{word_published}");
    let word_entry_id = word_published["word"]["id"].as_str().unwrap().to_owned();
    let word_entry_uuid = Uuid::parse_str(&word_entry_id).unwrap();
    let word_publication_id = current_publication_id(&pool, word_entry_uuid).await;
    let referenced_sense_id =
        word_published["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();

    // 先在目标词草稿里删掉将被引用的那条词义：此刻还没有任何入站引用，草稿放行。
    let mut without_referenced_sense = writable_v3_meanings(&word_published);
    let spare = without_referenced_sense["pos"][0]["senses"][1].clone();
    without_referenced_sense["pos"][0]["senses"] = json!([spare]);
    let word_pruned =
        save_v3_meanings(&state, &bearer, &word_published, without_referenced_sense).await;

    // 短语把成分钉在目标词的当前发布版本上（快照里那条词义还在），创建并发布。
    let component = resolved_component_json(&word_published, word_publication_id, "uk", "guarded");
    let component_id = Uuid::parse_str(component["id"].as_str().unwrap()).unwrap();
    let phrase_draft = create_v3_phrase_with_sense_components(
        &state,
        &bearer,
        "guarded phrase",
        json!([component]),
    )
    .await;
    let (status, phrase_published) = publish_reviewed_v3(&state, &bearer, &phrase_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{phrase_published}");
    let phrase_entry_id = phrase_published["word"]["id"].as_str().unwrap().to_owned();
    let phrase_publication_id =
        current_publication_id(&pool, Uuid::parse_str(&phrase_entry_id).unwrap()).await;

    // 发布已删掉该词义的草稿：短语当前发布版本仍引用它，fail closed 且点名来源。
    let (status, blocked) = publish_ready_v3(&state, &bearer, &word_pruned).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "释义级成分引用的词义不得被删掉后发布：{blocked}"
    );
    let references = inbound_reference_conflict_items(&blocked);
    assert_eq!(references.len(), 2, "{blocked}");
    let reference = references
        .iter()
        .find(|item| item["kind"] == "publication_sense_ref")
        .unwrap();
    assert_eq!(reference["kind"], "publication_sense_ref");
    assert_eq!(reference["stale"], true);
    assert_eq!(reference["target"]["sense_id"], referenced_sense_id);
    assert_eq!(
        reference["target"]["pos_id"], word_published["word"]["forms"]["pos"][0]["pos_id"],
        "即使草稿节点已删除，来源快照仍应保留完整目标身份：{reference}"
    );
    assert_eq!(reference["source"]["entry_id"], json!(phrase_entry_id));
    assert_eq!(
        reference["source"]["publication_id"],
        json!(phrase_publication_id)
    );
    assert_eq!(reference["source"]["node_id"], json!(component_id));
    assert_eq!(reference["source"]["reference_kind"], "phrase_component");
    assert_eq!(reference["source"]["entry_kind"], "phrase");
    assert_eq!(reference["source"]["entry_status"], "published");
    assert_eq!(
        reference["source"]["entry_headword"],
        phrase_published["word"]["presentation"]["label"]
    );
    // 来源与发布引用表一致。
    let blocking_refs: Vec<(Uuid, String)> = sqlx::query_as(
        r#"
        SELECT source_node_id, reference_kind
        FROM lexicon.entry_publication_sense_refs
        WHERE target_entry_id = $1 AND target_sense_id = $2
        "#,
    )
    .bind(word_entry_uuid)
    .bind(Uuid::parse_str(referenced_sense_id.as_str().unwrap()).unwrap())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        blocking_refs,
        vec![(component_id, "phrase_component".to_owned())]
    );

    // 草稿再保存放行：那条词义在已保存内容里本来就没有了，不是这次改动破坏的。
    // 已失效的旧引用只挡发布（上面已断言），不挡草稿保存，否则编辑者自己解不开。
    let (status, word_resaved) = save_v3_meanings_raw(
        &state,
        &bearer,
        &word_entry_id,
        word_pruned["word"]["revision"].as_i64().unwrap(),
        writable_v3_meanings(&word_pruned),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{word_resaved}");
    assert_eq!(
        entry_revision(&pool, word_entry_uuid).await,
        word_pruned["word"]["revision"].as_i64().unwrap() + 1
    );

    // 归档短语解除入站守卫，目标词才能把那条词义发布掉。
    let (status, phrase_archived) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{phrase_entry_id}/archive"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({
            "base_revision": phrase_published["word"]["revision"],
            "base_lifecycle_revision": phrase_published["word"]["lifecycle_revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{phrase_archived}");
    let (status, word_republished) = publish_reviewed_v3(&state, &bearer, &word_resaved).await;
    assert_eq!(status, StatusCode::CREATED, "{word_republished}");

    // 垃圾桶只恢复草稿；旧发布中的失效成分不得自动公开，重新发布仍须校验。
    let (status, restore_blocked) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{phrase_entry_id}/restore"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({"restore_as":"draft",
            "base_revision": phrase_archived["word"]["revision"],
            "base_lifecycle_revision": phrase_archived["word"]["lifecycle_revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restore_blocked}");
    assert_eq!(restore_blocked["word"]["status"], "draft");
    assert!(
        sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT current_publication_id FROM lexicon.entries WHERE id=$1"
        )
        .bind(Uuid::parse_str(&phrase_entry_id).unwrap())
        .fetch_one(&pool)
        .await
        .unwrap()
        .is_none()
    );
    let (status, blocked_publish) = publish_ready_v3(&state, &bearer, &restore_blocked).await;
    assert!(
        status.is_client_error(),
        "失效成分必须在重新发布时拒绝：{blocked_publish}"
    );
}

/// 释义级绑定的立身之本：同一短语的不同释义各带各的成分，互不串味，
/// 而且例句关联固化的是**被选中的那一条** sense 的成分。
#[sqlx::test]
async fn v3_sense_phrase_components_are_bound_per_sense_not_shared(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let target_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, target_published) = publish_reviewed_v3(&state, &bearer, &target_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_publication_id = current_publication_id(
        &pool,
        Uuid::parse_str(target_published["word"]["id"].as_str().unwrap()).unwrap(),
    )
    .await;

    let (entry_id, forms) = create_v3_phrase_draft(&state, &bearer, "split phrase").await;
    let (_, forms_saved) =
        save_publishable_forms(&state, &bearer, &entry_id, 1, "complete", forms).await;
    let entry_uuid = Uuid::parse_str(&entry_id).unwrap();
    let mut meanings =
        phrase_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());

    let first_component =
        resolved_component_json(&target_published, target_publication_id, "uk", "split");
    let second_component =
        resolved_component_json(&target_published, target_publication_id, "uk", "phrase");
    let first_component_id = Uuid::parse_str(first_component["id"].as_str().unwrap()).unwrap();
    let second_component_id = Uuid::parse_str(second_component["id"].as_str().unwrap()).unwrap();
    meanings["pos"][0]["senses"][0]["component_usages"] = json!([first_component]);

    let second_sense_id = Uuid::now_v7();
    let second_sense = json!({
        "id": second_sense_id,
        "sub_pos": "",
        "level": "A1",
        "sense_group_id": meanings["sense_groups"][0]["id"],
        "frequency": "100",
        "depends_on_context": false,
        "definitions": [{
            "definition_mode": "zh_definition",
            "id": Uuid::now_v7(),
            "content_id": Uuid::now_v7(),
            "level": "A1",
            "grammar_structure_id": meanings["pos"][0]["grammar_structures"][0]["id"],
            "content": rich_text("第二个词义")
        }],
        "sentences": [],
        "relations": [],
        "component_usages": [second_component]
    });
    meanings["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(second_sense);

    let saved = save_v3_meanings(&state, &bearer, &forms_saved, meanings).await;
    let first_sense_uuid = Uuid::parse_str(
        saved["word"]["meanings"]["pos"][0]["senses"][0]["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["literal"],
        "split"
    );
    assert_eq!(
        saved["word"]["meanings"]["pos"][0]["senses"][1]["component_usages"][0]["literal"],
        "phrase",
        "第二条释义必须拿到自己的成分，而不是第一条的：{saved}"
    );
    // 两边按同一个键排序再比：SQL 侧是 ORDER BY sense_id, ordinal，期望值也照此排，
    // 否则断言的通过与否会取决于 uuid 的生成顺序。
    let mut expected_rows = vec![
        (
            first_component_id,
            first_sense_uuid,
            0i16,
            "split".to_owned(),
        ),
        (
            second_component_id,
            second_sense_id,
            0i16,
            "phrase".to_owned(),
        ),
    ];
    expected_rows.sort_by_key(|(_, sense_id, ordinal, _)| (*sense_id, *ordinal));
    assert_eq!(
        sense_component_rows(&pool, entry_uuid).await,
        expected_rows,
        "两条成分行必须各挂各的 sense"
    );

    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");

    let (status, discovered) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "q": "split phrase", "match": "exact",
            "page_size": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{discovered}");
    let phrase_candidate = discovered["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["entry_id"] == entry_id)
        .expect("discovery must return the published phrase");
    let senses = phrase_candidate["senses"].as_array().unwrap();
    assert_eq!(senses.len(), 2, "{phrase_candidate}");
    assert_eq!(senses[0]["component_usages"][0]["literal"], "split");
    assert_eq!(
        senses[1]["component_usages"][0]["literal"], "phrase",
        "候选的每条 sense 必须带自己的成分：{phrase_candidate}"
    );
}

#[sqlx::test]
async fn v3_sense_component_capability_is_always_on(pool: PgPool) {
    // 开关已移除：能力位恒为 true 并继续下发，写入非空成分不再被 503 拦。
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let (entry_id, forms) = create_v3_phrase_draft(&state, &bearer, "capability phrase").await;
    let (_, forms_saved) =
        save_v3_forms_after_impact(&state, &bearer, &entry_id, 1, "complete", forms).await;
    let capabilities = &forms_saved["word"]["capabilities"];
    assert_eq!(
        capabilities["sense_component_usages"], true,
        "能力位恒开且键必须在场，按能力位判断的客户端才不必跟着后端同批部署：{capabilities}"
    );
    assert_eq!(
        capabilities["draft_relation_prebinding"], false,
        "既有能力位仍旧无条件输出"
    );

    let mut meanings =
        phrase_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());
    meanings["pos"][0]["senses"][0]["component_usages"] = json!([{
        "id": Uuid::now_v7(),
        "state": "unresolved",
        "literal": "capability"
    }]);
    let (status, accepted) = save_v3_meanings_raw(
        &state,
        &bearer,
        &entry_id,
        forms_saved["word"]["revision"].as_i64().unwrap(),
        meanings,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "写入闸已随开关一并移除，非空成分应当直接落库：{accepted}"
    );

    let (status, reread) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reread}");
    assert_eq!(
        reread["word"]["capabilities"]["sense_component_usages"],
        true
    );
}

#[sqlx::test]
async fn v3_phrase_with_sense_components_can_still_be_hard_deleted(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let word_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, word_published) = publish_reviewed_v3(&state, &bearer, &word_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{word_published}");
    let word_publication_id = current_publication_id(
        &pool,
        Uuid::parse_str(word_published["word"]["id"].as_str().unwrap()).unwrap(),
    )
    .await;

    let phrase = create_v3_phrase_with_sense_components(
        &state,
        &bearer,
        "deletable phrase",
        json!([resolved_component_json(
            &word_published,
            word_publication_id,
            "uk",
            "deletable"
        )]),
    )
    .await;
    let phrase_entry_id = phrase["word"]["id"].as_str().unwrap().to_owned();
    let phrase_uuid = Uuid::parse_str(&phrase_entry_id).unwrap();
    assert_eq!(sense_component_rows(&pool, phrase_uuid).await.len(), 1);

    // 成分行对 lexicon.nodes 是 ON DELETE RESTRICT，硬删词条时必须仍能整条清掉。
    let (status, deleted) = call(
        &state,
        Method::DELETE,
        &format!("{ROOT}/entries/{phrase_entry_id}"),
        &bearer,
        None,
        Some(json!({
            "base_revision": phrase["word"]["revision"],
            "base_lifecycle_revision": phrase["word"]["lifecycle_revision"]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "未发布短语必须可硬删：{deleted}"
    );
    let remaining: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.v3_phrase_sense_component_usages WHERE entry_id = $1",
    )
    .bind(phrase_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0, "词条删除后不得残留成分行");
}

#[sqlx::test]
async fn v3_surface_warning_tokens_bind_actor_command_revision_digest_and_policy(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    // 「换个人用同一个 token」这一断言要走超管：普通管理员会先撞上草稿归属守卫
    // （403 entry_edit_forbidden，见 draft_writes_are_restricted_to_their_creator_unless_super_admin），
    // 根本到不了 token 校验。超管豁免归属、但不豁免 token 的 actor 绑定——正好把这条钉住。
    let other_admin_id = seed_admin_with_role(&pool, AdminRole::SuperAdmin).await;
    let bearer = token(&state, admin_id);
    let other_bearer = token(&state, other_admin_id);
    seed_dictionary_word(&pool, "harbour").await;
    seed_dictionary_word(&pool, "dockyard").await;

    let (status, first_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "harbour"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_detection}");
    assert_eq!(first_detection["requires_acknowledgement"], false);
    let (status, first_created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": first_detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first_created}");
    let first_entry_id = first_created["word"]["id"].as_str().unwrap();
    let first_forms = complete_v3_forms_fixture();
    let (status, first_impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{first_entry_id}/steps/forms/impact"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "content": first_forms.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_impact}");
    let mut first_forms_input = json!({
        "schema_version": 3,
        "base_revision": 1,
        "intent": "complete",
        "content": first_forms
    });
    if let Some(token) = first_impact["confirmation_token"].as_str() {
        first_forms_input["confirmed_impact_token"] = json!(token);
    }
    let (status, first_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{first_entry_id}/steps/forms"),
        &bearer,
        None,
        Some(first_forms_input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_saved}");

    let (status, duplicate_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "harbour"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{duplicate_detection}");
    assert_eq!(duplicate_detection["requires_acknowledgement"], true);
    assert_eq!(
        duplicate_detection["surface_match_page"]["schema_version"],
        3
    );
    assert_eq!(
        duplicate_detection["surface_match_page"]["items"][0]["match_kind"],
        "form_variant_v3"
    );
    assert_eq!(
        duplicate_detection["surface_match_page"]["items"][0]["match"]["entry_id"],
        first_entry_id
    );
    let duplicate_create = json!({
        "schema_version": 3,
        "detection_id": duplicate_detection["detection_id"],
        "kind": "word"
    });
    let duplicate_key = Uuid::now_v7();
    let (status, required) =
        historical_word(&state, &bearer, duplicate_key, duplicate_create.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{required}");
    assert_eq!(required["code"], "surface_match_acknowledgement_required");
    assert_eq!(required["meta"]["surface_match_page"]["schema_version"], 3);
    let create_token = required["meta"]["surface_match_page"]["surface_confirmation_token"]
        .as_str()
        .unwrap();

    let mut forged_create = duplicate_create.clone();
    forged_create["confirmed_surface_match_token"] = json!("forged-token");
    let (status, expired) = historical_word(&state, &bearer, duplicate_key, forged_create).await;
    assert_eq!(status, StatusCode::GONE, "{expired}");
    assert_eq!(expired["code"], "surface_match_snapshot_expired");

    let mut confirmed_create = duplicate_create;
    confirmed_create["confirmed_surface_match_token"] = json!(create_token);
    let (status, second_created) =
        create_annotated_fixture(&state, &bearer, duplicate_key, confirmed_create).await;
    assert_eq!(status, StatusCode::CREATED, "{second_created}");

    let (status, policy_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "harbour"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{policy_detection}");
    let policy_token = policy_detection["surface_match_page"]["surface_confirmation_token"]
        .as_str()
        .unwrap();
    let policies = state.surface_policy_store_for_test();
    policies
        .transition(
            &pool,
            SurfacePolicyNameV2::SurfaceWarningAcknowledgement,
            false,
        )
        .await
        .unwrap();
    let (status, policy_changed) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": policy_detection["detection_id"],
            "kind": "word",
            "confirmed_surface_match_token": policy_token
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{policy_changed}");
    assert_eq!(policy_changed["code"], "surface_policy_changed");
    policies
        .transition(
            &pool,
            SurfacePolicyNameV2::SurfaceWarningAcknowledgement,
            true,
        )
        .await
        .unwrap();

    let (status, editing_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "dockyard"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{editing_detection}");
    let (status, editing_entry) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": editing_detection["detection_id"],
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{editing_entry}");
    let editing_entry_id = editing_entry["word"]["id"].as_str().unwrap();
    let editing_forms = complete_v3_forms_fixture();
    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{editing_entry_id}/steps/forms/impact"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "content": editing_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_eq!(impact["surface_match_page"]["schema_version"], 3);
    let forms_token = impact["surface_match_page"]["surface_confirmation_token"]
        .as_str()
        .unwrap();
    assert_eq!(impact["requires_confirmation"], false);
    assert_eq!(impact["affected"], json!([]));
    assert!(
        impact["surface_match_page"]
            .get("impact_confirmation_token")
            .is_none()
    );

    let forms_candidate_variant_ids = impact["surface_match_page"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["match_kind"] == "form_variant_v3")
        .map(|item| Uuid::parse_str(item["match"]["variant_id"].as_str().unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert!(!forms_candidate_variant_ids.is_empty());
    sqlx::query(
        r#"
        UPDATE lexicon.surface_sources
        SET is_deleted = TRUE
        WHERE content_schema_version = 3
          AND source_node_id = ANY($1)
          AND is_deleted = FALSE
        "#,
    )
    .bind(&forms_candidate_variant_ids)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _, disappeared) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{editing_entry_id}/steps/forms"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "confirmed_surface_match_token": forms_token,
            "content": editing_forms
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{disappeared}");
    assert_eq!(disappeared["code"], "surface_matches_changed");
    assert!(disappeared["meta"]["surface_match_page"].is_null());
    sqlx::query(
        r#"
        UPDATE lexicon.surface_sources
        SET is_deleted = FALSE
        WHERE content_schema_version = 3
          AND source_node_id = ANY($1)
        "#,
    )
    .bind(&forms_candidate_variant_ids)
    .execute(&pool)
    .await
    .unwrap();

    let (status, _, wrong_actor) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{editing_entry_id}/steps/forms"),
        &other_bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "confirmed_surface_match_token": forms_token,
            "content": editing_forms
        }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{wrong_actor}");
    assert_eq!(wrong_actor["code"], "surface_match_snapshot_expired");

    let mut changed_forms = editing_forms;
    changed_forms["pos"][0]["form_groups"][0]["is_regular"] = json!(false);
    let (status, _, digest_changed) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{editing_entry_id}/steps/forms"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "confirmed_surface_match_token": forms_token,
            "content": changed_forms
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{digest_changed}");
    assert_eq!(digest_changed["code"], "surface_matches_changed");
    let refreshed_token =
        digest_changed["meta"]["surface_match_page"]["surface_confirmation_token"]
            .as_str()
            .unwrap();
    assert!(
        digest_changed["meta"]["surface_match_page"]
            .get("impact_confirmation_token")
            .is_none()
    );
    let (status, saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{editing_entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "confirmed_surface_match_token": refreshed_token,
            "content": changed_forms
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["word"]["revision"], 2);

    let evidence_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.entry_forms_surface_acknowledgements WHERE entry_id = $1",
    )
    .bind(Uuid::parse_str(editing_entry_id).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        evidence_count, 1,
        "successful V3 forms acknowledgement must be audited"
    );
}

// Approved C1 HTTP cases: I12/I13/I14/I16 plus R01a's fail-closed gate.
// These tests intentionally prove that no V3 row is written before C2 storage exists.
#[sqlx::test]
async fn v3_create_unknown_version_and_publication_paths_fail_closed(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "colour"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "smart_lexicon_v3_detection_unavailable");

    let (status, content_type, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries"),
        &bearer,
        Some(Uuid::now_v7()),
        json!({
            "schema_version": 3,
            "detection_id": Uuid::now_v7(),
            "kind": "word"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(content_type, "application/problem+json");
    assert_eq!(body["code"], "capability_unavailable");
    assert_eq!(body["status"], 410);
    let stored_entries: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored_entries, 0, "退役的创建路由不能产生旧版词条");

    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries"),
        &bearer,
        Some(Uuid::now_v7()),
        json!({
            "schema_version": 3,
            "detection_id": Uuid::now_v7(),
            "kind": "phrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "capability_unavailable");

    let entry_id = Uuid::now_v7();
    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/validate"),
        &bearer,
        None,
        json!({"schema_version": "3", "base_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_request_body");

    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/validate"),
        &bearer,
        None,
        json!({"schema_version": 4, "base_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "unsupported_schema_version");

    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        Some(Uuid::now_v7()),
        json!({"schema_version": 3, "base_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "smart_lexicon_v3_storage_unavailable");

    let publication_id = Uuid::now_v7();
    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications/{publication_id}/rollback"),
        &bearer,
        Some(Uuid::now_v7()),
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "base_lifecycle_revision": 1
        }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "smart_lexicon_v3_storage_unavailable");

    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        None,
        json!({"schema_version": 3, "base_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["field"], "idempotency_key");

    let (status, _, body) = call_problem(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        Some(Uuid::now_v7()),
        json!({"schema_version": 3, "base_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "invalid_request_body");
    assert_eq!(body["field"], "base_revision");
}

#[sqlx::test]
async fn v3_forms_http_contract_reports_deep_membership_location_before_storage_gate(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let entry_id = Uuid::now_v7();
    let form_id = Uuid::now_v7();
    let group_id = Uuid::now_v7();
    let membership_id = Uuid::now_v7();
    let duplicate_membership_id = Uuid::now_v7();
    let mut body = json!({
        "schema_version": 3,
        "base_revision": 1,
        "intent": "complete",
        "content": {
            "pos": [{
                "pos_id": Uuid::now_v7(),
                "pos": "noun",
                "forms": [{
                    "id": form_id,
                    "form_type": "base",
                    "regional_variants": {
                        "mode": "common",
                        "common": {
                            "id": Uuid::now_v7(),
                            "dialect": "common",
                            "spelling": "colour",
                            "origin": "manual",
                            "pronunciations": [{
                                "id": Uuid::now_v7(),
                                "dict_phonetic": "/kala/",
                                "actual_pron": "kala",
                                "style": "normal"
                            }]
                        }
                    }
                }],
                "form_groups": [{
                    "id": group_id,
                    "is_regular": true,
                    "scope": "general",
                    "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
                    "members": [{"id": membership_id, "form_id": form_id}]
                }]
            }]
        }
    });
    let valid_body = body.clone();

    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{response}");
    assert_eq!(response["code"], "smart_lexicon_v3_storage_unavailable");

    body["content"]["pos"][0]["form_groups"][0]["members"] = json!([
        {"id": membership_id, "form_id": form_id},
        {"id": duplicate_membership_id, "form_id": form_id}
    ]);
    let (status, content_type, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(content_type, "application/problem+json");
    assert_eq!(response["code"], "validation_failed");
    let issue = response["field_issues"]
        .as_array()
        .and_then(|issues| {
            issues
                .iter()
                .find(|issue| issue["code"] == "form_group_membership_invalid")
        })
        .expect("应返回重复 membership 的稳定 issue");
    assert_eq!(issue["schema_version"], 3);
    assert_eq!(issue["node_id"], duplicate_membership_id.to_string());
    assert_eq!(
        issue["node_location"]["membership_id"],
        duplicate_membership_id.to_string()
    );
    assert_eq!(issue["node_location"]["form_id"], form_id.to_string());
    assert_eq!(
        issue["node_location"]["form_group_id"],
        group_id.to_string()
    );

    // pronoun 这类 allowed_form_types=[] 的 POS 也能挂非 base 词形；原形留在组里，
    // 否则会先撞上「每组至少一个原形」这条规则，测不到 catalog 放行。
    let mut shared_form_type = valid_body.clone();
    shared_form_type["content"]["pos"][0]["pos"] = json!("pronoun");
    let comparative_form_id = Uuid::now_v7();
    let comparative_membership_id = Uuid::now_v7();
    let mut comparative_form = shared_form_type["content"]["pos"][0]["forms"][0].clone();
    comparative_form["id"] = json!(comparative_form_id);
    comparative_form["form_type"] = json!("comparative");
    comparative_form["regional_variants"]["common"]["id"] = json!(Uuid::now_v7());
    comparative_form["regional_variants"]["common"]["pronunciations"][0]["id"] =
        json!(Uuid::now_v7());
    shared_form_type["content"]["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .push(comparative_form);
    shared_form_type["content"]["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": comparative_membership_id,
            "form_id": comparative_form_id
        }));
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        shared_form_type,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{response}");
    assert_eq!(response["code"], "smart_lexicon_v3_storage_unavailable");

    let mut invalid_dialect_rules = valid_body.clone();
    invalid_dialect_rules["content"]["pos"][0]["form_groups"][0]["dialect_rules"] = json!({
        "spelling_mode": "distinguish",
        "phonetic_mode": "unified"
    });
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        invalid_dialect_rules,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let issue = response["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "dialect_rules_invalid")
        .expect("DU 组合应定位到变化组的 dialect_rules");
    assert_eq!(issue["field"], "dialect_rules");
    assert_eq!(issue["node_id"], group_id.to_string());
    assert_eq!(
        issue["node_location"]["form_group_id"],
        group_id.to_string()
    );
    assert!(issue["node_location"]["pos_id"].is_string());
    assert!(issue["node_location"].get("form_id").is_none());

    let mut missing_dialect_rules = valid_body.clone();
    missing_dialect_rules["content"]["pos"][0]["form_groups"][0]
        .as_object_mut()
        .unwrap()
        .remove("dialect_rules");
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        missing_dialect_rules,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert!(response["field_issues"].as_array().is_some_and(|issues| {
        issues.iter().any(|issue| {
            issue["code"] == "dialect_rules_invalid" && issue["field"] == "dialect_rules"
        })
    }));

    // 英美配置已下沉到组：词性上再带 dialect_rules 就是未知字段。
    let mut pos_level_rules = valid_body.clone();
    pos_level_rules["content"]["pos"][0]["dialect_rules"] =
        json!({"spelling_mode": "unified", "phonetic_mode": "unified"});
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        pos_level_rules,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "invalid_request_body");

    // 一形一组：第二个组再引用同一词形，422 定位到后出现的 membership。
    let second_group_id = Uuid::now_v7();
    let second_membership_id = Uuid::now_v7();
    let mut shared_form = valid_body.clone();
    shared_form["content"]["pos"][0]["form_groups"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": second_group_id,
            "is_regular": false,
            "scope": "general",
            "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
            "members": [{"id": second_membership_id, "form_id": form_id}]
        }));
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        shared_form,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "validation_failed");
    let issue = response["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "form_group_membership_invalid")
        .expect("同一词形出现在两个组必须拒绝");
    assert_eq!(issue["field"], "form_id");
    assert_eq!(issue["node_id"], second_membership_id.to_string());
    assert_eq!(
        issue["node_location"]["form_group_id"],
        second_group_id.to_string()
    );
    assert_eq!(issue["node_location"]["form_id"], form_id.to_string());

    let mixed_form_id = Uuid::now_v7();
    let mut mixed_regional_modes = valid_body.clone();
    mixed_regional_modes["content"]["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": mixed_form_id,
            "form_type": "plural",
            "regional_variants": {
                "mode": "uk_us",
                "uk": {
                    "id": Uuid::now_v7(),
                    "dialect": "uk",
                    "spelling": "colours",
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "/kalaz/",
                        "actual_pron": "kalaz",
                        "style": "normal"
                    }]
                },
                "us": {
                    "id": Uuid::now_v7(),
                    "dialect": "us",
                    "spelling": "colors",
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "/kalarz/",
                        "actual_pron": "kalarz",
                        "style": "normal"
                    }]
                }
            }
        }));
    mixed_regional_modes["content"]["pos"][0]["form_groups"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": Uuid::now_v7(),
            "is_regular": false,
            "scope": "general",
            "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
            "members": [{"id": Uuid::now_v7(), "form_id": mixed_form_id}]
        }));
    let mut mixed_regional_modes_save = mixed_regional_modes.clone();
    mixed_regional_modes_save["intent"] = json!("save");
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        mixed_regional_modes_save,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "草稿保存应越过英美结构一致性校验：{response}"
    );
    assert_eq!(response["code"], "smart_lexicon_v3_storage_unavailable");
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        mixed_regional_modes,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "validation_failed");
    let issue = response["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| {
            issue["code"] == "invalid_regional_variant_shape"
                && issue["node_id"] == mixed_form_id.to_string()
        })
        .expect("跨 form group 混用 common/uk_us 应定位冲突 form");
    assert_eq!(issue["field"], "regional_variants");
    assert_eq!(issue["node_location"]["form_id"], mixed_form_id.to_string());
    assert_eq!(issue["node_location"]["form_group_id"], Value::Null);
    assert!(issue["node_location"]["pos_id"].is_string());

    let mut unknown_form_type = valid_body.clone();
    unknown_form_type["content"]["pos"][0]["forms"][0]["form_type"] = json!("invalid-form-type");
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        unknown_form_type,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "validation_failed");
    let issue = response["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "invalid_form_type_for_part_of_speech")
        .expect("非法词形编码应返回稳定 V3 issue");
    assert_eq!(issue["field"], "form_type");
    assert_eq!(issue["node_id"], form_id.to_string());
    assert_eq!(issue["node_location"]["form_id"], form_id.to_string());

    let mut missing_style = valid_body.clone();
    missing_style["content"]["pos"][0]["forms"][0]["regional_variants"]["common"]["pronunciations"]
        [0]
    .as_object_mut()
    .unwrap()
    .remove("style");
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        missing_style,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let issue = response["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["field"] == "style")
        .expect("complete 缺 style 应返回 pronunciation_required");
    assert_eq!(issue["code"], "pronunciation_required");
    assert!(issue["node_location"]["pronunciation_id"].is_string());

    let mut too_long = valid_body;
    too_long["content"]["pos"][0]["forms"][0]["regional_variants"]["common"]["spelling"] =
        json!("a".repeat(201));
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        too_long,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert!(has_issue(&response, "content_limit_exceeded"));

    let stored_entries: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored_entries, 0);
}

#[sqlx::test]
async fn v3_meanings_extra_fields_and_node_limits_fail_before_storage_gate(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let entry_id = Uuid::now_v7();

    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "save",
            "content": {"sense_groups": [], "pos": [], "unexpected": true}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["code"], "invalid_request_body");

    let grammar_id = Uuid::now_v7();
    let variant_id = Uuid::now_v7();
    let meanings_with_rich_text = |text: String, liaisons: Vec<usize>| {
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "save",
            "content": {
                "sense_groups": [],
                "pos": [{
                    "pos_id": Uuid::now_v7(),
                    "grammar_structures": [{
                        "id": grammar_id,
                        "variants": [{
                            "id": variant_id,
                            "dialect": "common",
                            "content": {
                                "version": 1,
                                "text": text,
                                "spans": [],
                                "liaisons": liaisons
                            }
                        }]
                    }],
                    "senses": []
                }]
            }
        })
    };
    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        meanings_with_rich_text("a".repeat(5000), vec![0; 2000]),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "RichText 边界值应通过契约校验后命中 C1 storage gate：{problem}"
    );

    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        meanings_with_rich_text("a".repeat(5001), Vec::new()),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "content_limit_exceeded"));

    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        meanings_with_rich_text(String::new(), vec![0; 2001]),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "content_limit_exceeded"));

    let sense_groups = (0..=2000)
        .map(|index| {
            json!({
                "id": Uuid::now_v7(),
                "name_zh": index.to_string(),
                "name_en": index.to_string()
            })
        })
        .collect::<Vec<_>>();
    let (status, _, problem) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "save",
            "content": {"sense_groups": sense_groups, "pos": []}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(has_issue(&problem, "content_limit_exceeded"));
    assert_eq!(problem["field_issues"][0]["schema_version"], 3);
}

async fn create_ready_v3_draft_with_sentences(
    state: &AppState,
    pool: &PgPool,
    bearer: &str,
    texts: &[&str],
) -> Value {
    create_ready_v3_sentences_fixture(state, pool, bearer, texts, false).await
}

async fn create_ready_v3_annotated_draft_with_sentences(
    state: &AppState,
    pool: &PgPool,
    bearer: &str,
    texts: &[&str],
) -> Value {
    create_ready_v3_sentences_fixture(state, pool, bearer, texts, true).await
}

async fn create_ready_v3_sentences_fixture(
    state: &AppState,
    pool: &PgPool,
    bearer: &str,
    texts: &[&str],
    annotate: bool,
) -> Value {
    let forms_saved = create_v3_forms_fixture(state, pool, bearer, annotate, true).await;
    let entry_id = forms_saved["word"]["id"].as_str().unwrap();
    let mut meanings =
        complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());
    let sense_id = meanings["pos"][0]["senses"][0]["id"].clone();
    meanings["pos"][0]["senses"][0]["sentences"] = Value::Array(
        texts
            .iter()
            .map(|text| {
                json!({
                    "id": Uuid::now_v7(),
                    "level": "B1",
                    "en_text": {
                        "mode": "unified",
                        "common": {
                            "id": Uuid::now_v7(),
                            "origin": "manual",
                            "value": rich_text(text)
                        }
                    },
                    "zh_text_id": Uuid::now_v7(),
                    "zh_text": rich_text("测试译文。"),
                    "links": [{
                        "word_id": entry_id,
                        "sense_id": sense_id,
                        "role": "focus"
                    }]
                })
            })
            .collect(),
    );
    let (status, saved) = call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "complete",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    saved
}

/// 把响应体里的词义搬成可写形状：例句关联是服务端投影，写请求不接受。
fn writable_v3_meanings(word: &Value) -> Value {
    strip_response_only_sentence_fields(word["word"]["meanings"].clone())
}

fn strip_response_only_sentence_fields(mut meanings: Value) -> Value {
    for sentence in meanings["pos"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .flat_map(|pos| pos["senses"].as_array_mut().into_iter().flatten())
        .flat_map(|sense| sense["sentences"].as_array_mut().into_iter().flatten())
    {
        let sentence = sentence.as_object_mut().unwrap();
        sentence.remove("associations");
        sentence.remove("associations_state");
    }
    meanings
}

async fn save_v3_meanings_raw(
    state: &AppState,
    bearer: &str,
    entry_id: &str,
    base_revision: i64,
    content: Value,
) -> (StatusCode, Value) {
    call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "intent": "complete",
            "content": content
        })),
    )
    .await
}

async fn save_v3_meanings(state: &AppState, bearer: &str, word: &Value, meanings: Value) -> Value {
    let entry_id = word["word"]["id"].as_str().unwrap();
    let meanings = strip_response_only_sentence_fields(meanings);
    let (status, saved) = call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": word["word"]["revision"],
            "intent": "complete",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    saved
}

async fn publish_ready_v3(state: &AppState, bearer: &str, word: &Value) -> (StatusCode, Value) {
    call(
        state,
        Method::POST,
        &format!(
            "{ROOT}/entries/{}/publications",
            word["word"]["id"].as_str().unwrap()
        ),
        bearer,
        Some(Uuid::now_v7()),
        Some(json!({
            "schema_version": 3,
            "base_revision": word["word"]["revision"]
        })),
    )
    .await
}

#[sqlx::test]
async fn v3_forms_resave_preserves_sentence_translation_node_roles(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let saved = create_ready_v3_draft_with_sentences(
        &state,
        &pool,
        &bearer,
        &["The same forms save must preserve this translation."],
    )
    .await;
    let entry_id = saved["word"]["id"].as_str().unwrap();
    let sentence_before = first_sentence(&saved).clone();

    let (status, repeated) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": saved["word"]["revision"],
            "intent": "complete",
            "content": saved["word"]["forms"]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "词形重存不得破坏 V3 分层译文节点：{repeated}"
    );

    assert_eq!(
        first_sentence(&repeated)["id"],
        sentence_before["id"],
        "重复保存不得替换 sentence 节点身份"
    );
    assert_eq!(
        first_sentence(&repeated)["zh_text_id"],
        sentence_before["zh_text_id"],
        "重复保存不得替换中文译文别名节点身份"
    );
    assert_eq!(
        first_sentence(&repeated)["zh_translations"],
        sentence_before["zh_translations"]
    );
    let translation_id =
        Uuid::parse_str(first_sentence(&repeated)["zh_text_id"].as_str().unwrap()).unwrap();
    let stored_roles: (String, String, bool, String) = sqlx::query_as(
        r#"
        SELECT node.node_role, translation.field_role, node.stable_slot, translation.language
        FROM lexicon.nodes node
        JOIN lexicon.text_variants translation ON translation.id = node.id
        WHERE node.entry_id = $1::uuid AND node.id = $2::uuid
        "#,
    )
    .bind(entry_id)
    .bind(translation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored_roles,
        (
            "meanings.zh_translation".to_owned(),
            "zh_translation_balanced_fluency".to_owned(),
            false,
            "zh".to_owned()
        )
    );
}

/// 发布路径的 V2 往返曾把每句多档 zh_translations 塌成 1 档（既有缺陷）。
/// 钉住：发布响应与不可变快照都保留全部三档；带纯文本关联的发布同样保留。
#[sqlx::test]
async fn v3_publish_preserves_all_sentence_translation_bands(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let word = create_ready_v3_annotated_draft_with_sentences(
        &state,
        &pool,
        &bearer,
        &["A sentence with three bands."],
    )
    .await;
    let b_id = first_sentence(&word)["zh_translations"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 存三档译文（乱序给，落库后按初、中、高排）。
    let mut meanings = word["word"]["meanings"].clone();
    meanings["pos"][0]["senses"][0]["sentences"][0]["zh_translations"] = json!([
        {"id": Uuid::now_v7(), "band": "adapted_creation", "content": rich_text("高阶译文")},
        {"id": Uuid::now_v7(), "band": "word_for_word", "content": rich_text("初阶译文")},
        {"id": b_id, "band": "balanced_fluency", "content": rich_text("中阶译文")}
    ]);
    let saved = save_v3_meanings(&state, &bearer, &word, meanings).await;
    assert_eq!(
        first_sentence(&saved)["zh_translations"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "前置：保存后应有三档"
    );

    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");

    // 1) 发布响应保留三档，顺序与别名不变
    let bands: Vec<&str> = first_sentence(&published)["zh_translations"]
        .as_array()
        .unwrap_or_else(|| panic!("发布响应缺 zh_translations：{published}"))
        .iter()
        .map(|t| t["band"].as_str().unwrap())
        .collect();
    assert_eq!(
        bands,
        ["word_for_word", "balanced_fluency", "adapted_creation"],
        "发布响应必须保留全部三档：{published}"
    );
    assert_eq!(first_sentence(&published)["zh_text_id"], b_id);

    // 2) 不可变发布快照也保留三档
    let publication_id = current_publication_id(
        &pool,
        Uuid::parse_str(published["word"]["id"].as_str().unwrap()).unwrap(),
    )
    .await;
    let snapshot_bands: Value = sqlx::query_scalar(
        "SELECT snapshot->'meanings'->'pos'->0->'senses'->0->'sentences'->0->'zh_translations' \
         FROM lexicon.entry_publications WHERE id = $1",
    )
    .bind(publication_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let snapshot_bands: Vec<&str> = snapshot_bands
        .as_array()
        .unwrap_or_else(|| panic!("快照缺 zh_translations：{snapshot_bands}"))
        .iter()
        .map(|t| t["band"].as_str().unwrap())
        .collect();
    assert_eq!(
        snapshot_bands,
        ["word_for_word", "balanced_fluency", "adapted_creation"],
        "发布快照必须固化全部三档，否则下游只能读到 1 档"
    );

    // 3) 带纯文本关联的发布同样保留三档
    let source = create_ready_v3_annotated_draft_with_sentences(
        &state,
        &pool,
        &bearer,
        &["Another three-band sentence."],
    )
    .await;
    let src_sentence_b_id = first_sentence(&source)["zh_translations"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut src_meanings = source["word"]["meanings"].clone();
    src_meanings["pos"][0]["senses"][0]["sentences"][0]["zh_translations"] = json!([
        {"id": Uuid::now_v7(), "band": "adapted_creation", "content": rich_text("源高阶")},
        {"id": src_sentence_b_id, "band": "balanced_fluency", "content": rich_text("源中阶")},
        {"id": Uuid::now_v7(), "band": "word_for_word", "content": rich_text("源初阶")}
    ]);
    // 纯文本关联无需绑定词条即可随内容发布。
    src_meanings["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(),
        "relation": "synonym",
        "pending_target_headword": "handwritten relation",
        "score": "88.00"
    }]);
    let src_saved = save_v3_meanings(&state, &bearer, &source, src_meanings).await;
    let (status, src_published) = publish_reviewed_v3(&state, &bearer, &src_saved).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "带纯文本关联词的发布必须成功：{src_published}"
    );
    assert!(
        first_sentence(&src_published)["zh_translations"][0]["band"].is_string(),
        "前置：响应带 zh_translations"
    );
    let src_bands: Vec<&str> = first_sentence(&src_published)["zh_translations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["band"].as_str().unwrap())
        .collect();
    assert_eq!(
        src_bands,
        ["word_for_word", "balanced_fluency", "adapted_creation"],
        "带关联词发布必须保留三档：{src_published}"
    );
    assert_eq!(
        src_published["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0]["pending_target_headword"],
        "handwritten relation",
        "纯文本关联应保留文本：{src_published}"
    );
    // 投影也回填了三档
    let projected: Value = sqlx::query_scalar(
        "SELECT meanings->'pos'->0->'senses'->0->'sentences'->0->'zh_translations' \
         FROM lexicon.entry_editor_projection WHERE entry_id = $1",
    )
    .bind(Uuid::parse_str(source["word"]["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        projected.as_array().map(Vec::len),
        Some(3),
        "纯文本关联发布后投影必须保留三档"
    );
}

#[sqlx::test]
async fn v3_sentence_translations_save_three_bands_and_round_trip(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let word = create_ready_v3_draft_with_sentences(
        &state,
        &pool,
        &bearer,
        &["A sentence with three translations."],
    )
    .await;
    let entry_id = word["word"]["id"].as_str().unwrap();
    let sentence_id = first_sentence(&word)["id"].as_str().unwrap();
    let initial = &first_sentence(&word)["zh_translations"];
    assert_eq!(initial.as_array().unwrap().len(), 1);
    assert_eq!(initial[0]["band"], "balanced_fluency");

    let c_id = Uuid::now_v7();
    let b_id = initial[0]["id"].as_str().unwrap().to_owned();
    let a_id = Uuid::now_v7();
    let mut meanings = word["word"]["meanings"].clone();
    let sentence = &mut meanings["pos"][0]["senses"][0]["sentences"][0];
    // 首档别名那条显式带 language（走 UPDATE 路径），另两档省略（走 INSERT 路径），
    // 两条路径都必须把 zh 写进 text_variants.language。
    sentence["zh_translations"] = json!([
        {"id": a_id, "band": "adapted_creation", "content": rich_text("高阶译文")},
        {"id": c_id, "band": "word_for_word", "content": rich_text("初阶译文")},
        {"id": b_id, "band": "balanced_fluency", "content": rich_text("中阶译文"), "language": "zh"}
    ]);
    let saved = save_v3_meanings(&state, &bearer, &word, meanings).await;
    let translations = first_sentence(&saved)["zh_translations"]
        .as_array()
        .unwrap();
    assert_eq!(
        translations
            .iter()
            .map(|translation| translation["band"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["word_for_word", "balanced_fluency", "adapted_creation"]
    );
    assert!(
        translations
            .iter()
            .all(|translation| translation["language"] == "zh"),
        "请求缺省 language 的那几档，响应也要补成汉语：{saved}"
    );
    assert_eq!(first_sentence(&saved)["zh_text_id"], b_id);
    assert_eq!(first_sentence(&saved)["zh_text"]["text"], "中阶译文");

    let stored: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        r#"
        SELECT id, field_role, plain_text, language
        FROM lexicon.text_variants
        WHERE entry_id = $1::uuid
          AND owner_node_id = $2::uuid
          AND field_role LIKE 'zh_translation_%'
        ORDER BY sort_order
        "#,
    )
    .bind(entry_id)
    .bind(sentence_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 3);
    assert_eq!(
        stored
            .iter()
            .map(|(_, role, text, language)| (role.as_str(), text.as_str(), language.as_str()))
            .collect::<Vec<_>>(),
        [
            ("zh_translation_word_for_word", "初阶译文", "zh"),
            ("zh_translation_balanced_fluency", "中阶译文", "zh"),
            ("zh_translation_adapted_creation", "高阶译文", "zh"),
        ]
    );

    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(
        first_sentence(&reloaded)["zh_translations"],
        first_sentence(&saved)["zh_translations"]
    );

    // 例句难度等级与译文风格无关：改 level 不该把兼容字段指向另一档译文。
    let mut changed_level_meanings = reloaded["word"]["meanings"].clone();
    changed_level_meanings["pos"][0]["senses"][0]["sentences"][0]["level"] = json!("A1");
    let changed_level = save_v3_meanings(&state, &bearer, &reloaded, changed_level_meanings).await;
    assert_eq!(first_sentence(&changed_level)["zh_text_id"], b_id);
    assert_eq!(
        first_sentence(&changed_level)["zh_text"]["text"],
        "中阶译文"
    );
    assert_eq!(
        first_sentence(&changed_level)["zh_translations"],
        first_sentence(&saved)["zh_translations"]
    );

    let mut compatibility_meanings = changed_level["word"]["meanings"].clone();
    compatibility_meanings["pos"][0]["senses"][0]["sentences"][0]
        .as_object_mut()
        .unwrap()
        .remove("zh_translations");
    let compatibility_saved =
        save_v3_meanings(&state, &bearer, &changed_level, compatibility_meanings).await;
    assert_eq!(
        first_sentence(&compatibility_saved)["zh_translations"],
        first_sentence(&changed_level)["zh_translations"],
        "旧客户端缺少 zh_translations 时必须保留已有三档译文"
    );

    let mut explicit_clear = compatibility_saved["word"]["meanings"].clone();
    explicit_clear["pos"][0]["senses"][0]["sentences"][0]["zh_translations"] = json!([]);
    let explicitly_cleared =
        save_v3_meanings(&state, &bearer, &compatibility_saved, explicit_clear).await;
    let cleared_translations = first_sentence(&explicitly_cleared)["zh_translations"]
        .as_array()
        .unwrap();
    assert_eq!(cleared_translations.len(), 1);
    assert_eq!(cleared_translations[0]["id"], b_id);
    assert_eq!(cleared_translations[0]["content"]["text"], "中阶译文");
}

#[sqlx::test]
async fn v3_sentence_translations_allow_repeated_bands_and_independent_edits(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let word = create_ready_v3_annotated_draft_with_sentences(
        &state,
        &pool,
        &bearer,
        &["Multiple translations for one sentence."],
    )
    .await;
    let entry_id = word["word"]["id"].as_str().unwrap();
    let mut meanings = writable_v3_meanings(&word);
    let rows: Vec<Value> = ["adapted_creation", "balanced_fluency", "word_for_word"].into_iter().flat_map(|band| {
        (1..=2).map(move |index| json!({"id":Uuid::now_v7(),"band":band,"content":rich_text(&format!("{band} 译文 {index}"))}))
    }).collect();
    meanings["pos"][0]["senses"][0]["sentences"][0]["zh_translations"] = json!(rows);
    let saved = save_v3_meanings(&state, &bearer, &word, meanings).await;
    let expected = first_sentence(&saved)["zh_translations"].clone();
    assert_eq!(expected.as_array().unwrap().len(), 6);
    let stored: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, plain_text, language FROM lexicon.text_variants WHERE owner_node_id = $1::uuid AND field_role LIKE 'zh_translation_%' ORDER BY sort_order"
    ).bind(first_sentence(&saved)["id"].as_str().unwrap()).fetch_all(&pool).await.unwrap();
    assert_eq!(
        stored,
        expected
            .as_array()
            .unwrap()
            .iter()
            .map(|t| (
                Uuid::parse_str(t["id"].as_str().unwrap()).unwrap(),
                t["content"]["text"].as_str().unwrap().to_owned(),
                t["language"].as_str().unwrap().to_owned()
            ))
            .collect::<Vec<_>>(),
        "六条译文的语言列都要跟 wire 上的 language 一致"
    );
    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    assert_eq!(first_sentence(&published)["zh_translations"], expected);
    let publication_id = current_publication_id(&pool, Uuid::parse_str(entry_id).unwrap()).await;
    let snapshot: Value =
        sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE id = $1")
            .bind(publication_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        snapshot["meanings"]["pos"][0]["senses"][0]["sentences"][0]["zh_translations"],
        expected
    );

    // 同一个 ID 可改档；删除当前别名后由剩余译文重新产生兼容字段。
    let alias_id = first_sentence(&published)["zh_text_id"].clone();
    let mut edited = writable_v3_meanings(&published);
    let translations = edited["pos"][0]["senses"][0]["sentences"][0]["zh_translations"]
        .as_array_mut()
        .unwrap();
    translations.retain(|t| t["id"] != alias_id);
    let changed_id = translations[0]["id"].clone();
    translations[0]["band"] = json!("adapted_creation");
    translations[0]["content"] = rich_text("独立修改并改成高阶");
    let changed = save_v3_meanings(&state, &bearer, &published, edited).await;
    let after = first_sentence(&changed)["zh_translations"]
        .as_array()
        .unwrap();
    assert_eq!(after.len(), 5);
    assert!(!after.iter().any(|t| t["id"] == alias_id));
    assert_eq!(
        after.iter().find(|t| t["id"] == changed_id).unwrap()["content"]["text"],
        "独立修改并改成高阶"
    );
    assert_ne!(first_sentence(&changed)["zh_text_id"], alias_id);
    for translation in after.iter().filter(|t| t["id"] != changed_id) {
        assert!(expected.as_array().unwrap().contains(translation));
    }
    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        first_sentence(&reloaded)["zh_translations"],
        first_sentence(&changed)["zh_translations"]
    );
    let mut missing = writable_v3_meanings(&reloaded);
    missing["pos"][0]["senses"][0]["sentences"][0]
        .as_object_mut()
        .unwrap()
        .remove("zh_translations");
    let preserved = save_v3_meanings(&state, &bearer, &reloaded, missing).await;
    assert_eq!(
        first_sentence(&preserved)["zh_translations"],
        first_sentence(&changed)["zh_translations"]
    );

    // band 可重复，但一个稳定 ID 不能代表两条译文。
    let mut invalid = writable_v3_meanings(&preserved);
    let translations = invalid["pos"][0]["senses"][0]["sentences"][0]["zh_translations"]
        .as_array_mut()
        .unwrap();
    translations.push(translations[0].clone());
    let (status, _) = save_v3_meanings_raw(
        &state,
        &bearer,
        entry_id,
        preserved["word"]["revision"].as_i64().unwrap(),
        invalid,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test]
async fn v3_create_and_read_expose_the_original_detection_basis_dialect(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let us = format!("center{}", admin_id.simple());
    let uk = format!("centre{}", admin_id.simple());

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": us
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");

    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word",
            "headwords": {
                "mode": "distinguish",
                "uk": uk,
                "us": us,
                "source_dialect": "uk"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["word"]["detection_basis_dialect"], "us");

    let entry_id = created["word"]["id"].as_str().unwrap();
    let (status, read_back) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read_back}");
    assert_eq!(read_back["word"]["detection_basis_dialect"], "us");
}

#[sqlx::test]
async fn concurrent_empty_drafts_require_annotation_before_independent_creation(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let surface = format!("v3legacyrace{}", admin_id.simple());
    let mut detections = Vec::new();
    for _ in 0..2 {
        let (status, detection) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/detections"),
            &bearer,
            None,
            Some(json!({
                "schema_version": 3,
                "language": "en",
                "kind": "word",
                "surface": surface
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detection}");
        detections.push(detection);
    }
    let bodies = detections
        .iter()
        .map(|detection| {
            json!({
                "schema_version":3,"detection_id":detection["detection_id"],"kind":"word"
            })
        })
        .collect::<Vec<_>>();
    let keys = [Uuid::now_v7(), Uuid::now_v7()];
    let (first, second) = tokio::join!(
        historical_word(&state, &bearer, keys[0], bodies[0].clone()),
        historical_word(&state, &bearer, keys[1], bodies[1].clone())
    );
    let (created, required, loser) = match (first, second) {
        ((StatusCode::CREATED, created), (StatusCode::CONFLICT, required)) => {
            (created, required, 1)
        }
        ((StatusCode::CONFLICT, required), (StatusCode::CREATED, created)) => {
            (created, required, 0)
        }
        result => panic!("one empty creation must require annotation: {result:?}"),
    };
    assert_eq!(required["code"], "annotation_conflict");
    assert_eq!(
        required["meta"]["annotation_conflict"]["reason"],
        "required"
    );
    let (status, confirmed) =
        create_annotated_fixture(&state, &bearer, keys[loser], bodies[loser].clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{confirmed}");
    assert_ne!(created["word"]["id"], confirmed["word"]["id"]);
    let count = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*)
        FROM lexicon.v3_entry_state state
        JOIN lexicon.entries entry ON entry.id = state.entry_id
        WHERE entry.detection_snapshot ->> 'normalized_surface' = $1
        "#,
    )
    .bind(surface)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 2);
}

#[sqlx::test]
async fn clearing_v3_forms_allows_same_initial_headwords(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let sequential_surface = format!("v3clearhidden{}", admin_id.simple());
    let first = create_legacy_v3_empty_skeleton(&state, &bearer, &sequential_surface).await;
    let forms = complete_v3_forms_fixture();
    let (_impact, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &first.to_string(),
        1,
        "save",
        forms.clone(),
    )
    .await;
    assert_eq!(saved["word"]["revision"], 2);
    let _second = create_legacy_v3_empty_skeleton(&state, &bearer, &sequential_surface).await;
    let (_, cleared) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &first.to_string(),
        2,
        "save",
        json!({"pos": []}),
    )
    .await;
    assert_eq!(cleared["word"]["forms"]["pos"], json!([]));

    let concurrent_surface = format!("v3clearhiddenrace{}", admin_id.simple());
    let editing = create_legacy_v3_empty_skeleton(&state, &bearer, &concurrent_surface).await;
    let (_impact, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &editing.to_string(),
        1,
        "save",
        complete_v3_forms_fixture(),
    )
    .await;
    assert_eq!(saved["word"]["revision"], 2);
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": concurrent_surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, impact) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{editing}/steps/forms/impact"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"base_revision":2,"content":{"pos":[]}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    let clear_path = format!("{ROOT}/entries/{editing}/steps/forms");
    let clear = call(
        &state,
        Method::PUT,
        &clear_path,
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": 2,
            "intent": "save",
            "content": {"pos": []},
            "confirmed_impact_token": impact["confirmation_token"]
        })),
    );
    let create_key = Uuid::now_v7();
    let create_body =
        json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word"});
    let create = historical_word(&state, &bearer, create_key, create_body.clone());
    let (clear, mut create) = tokio::join!(clear, create);
    assert_eq!(clear.0, StatusCode::OK, "{:?}", clear.1);
    if create.1["code"] == "annotation_conflict" {
        create = create_annotated_fixture(&state, &bearer, create_key, create_body).await;
    }
    assert_eq!(create.0, StatusCode::CREATED, "{:?}", create.1);
    assert_ne!(clear.1["word"]["id"], create.1["word"]["id"]);
    let hidden_owners: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM lexicon.v3_entry_state state
        JOIN lexicon.entries entry ON entry.id = state.entry_id
        WHERE entry.kind = 'word'
          AND entry.archived_at IS NULL
          AND state.initial_headword_keys && $1
          AND NOT EXISTS (
              SELECT 1
              FROM lexicon.surface_sources source
              WHERE source.entry_id = state.entry_id
                AND source.is_deleted = FALSE
          )
        "#,
    )
    .bind(vec![
        format!("uk:{concurrent_surface}"),
        format!("us:{concurrent_surface}"),
    ])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(hidden_owners, 2);
}

#[sqlx::test]
async fn v3_create_confirms_case_change_with_archived_match_once(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    seed_dictionary_word(&pool, "guinea").await;
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"guinea"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, original) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word",
            "headwords":{"mode":"unified","common":"guinea"}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{original}");
    archive_v3_entry(&state, &bearer, &original).await;

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"Guinea"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert_eq!(detection["requires_acknowledgement"], true);
    assert_eq!(
        detection["surface_match_page"]["items"][0]["match"]["status"],
        "archived"
    );
    let body = json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word",
        "headwords":{"mode":"unified","common":"Guinea"},
        "confirmed_surface_match_token":detection["surface_match_page"]["surface_confirmation_token"]});
    let (status, created) = historical_word(&state, &bearer, Uuid::now_v7(), body).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "first confirmation must create: {created}"
    );
    assert_ne!(created["word"]["id"], original["word"]["id"]);
    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{}", created["word"]["id"].as_str().unwrap()),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(reloaded["word"]["presentation"]["label"], "Guinea");
    assert_eq!(
        reloaded["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["common"]["spelling"],
        "Guinea"
    );
    let (status, archived) = call(
        &state,
        Method::GET,
        &format!(
            "{ROOT}/entries/{}",
            original["word"]["id"].as_str().unwrap()
        ),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["word"]["status"], "archived");
}

#[sqlx::test]
async fn v3_create_rebinds_dictionary_base_forms_to_explicit_regional_headwords(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let surface = format!("v3regional{}", admin_id.simple());
    seed_dictionary_word(&pool, &surface).await;

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert_eq!(detection["builtin_dictionary"]["status"], "matched");

    let uk = format!("uk{}", admin_id.simple());
    let us = format!("us{}", admin_id.simple());
    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word",
            "headwords": {
                "mode": "distinguish",
                "uk": uk.clone(),
                "us": us.clone(),
                "source_dialect": "uk"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created["word"]["presentation"]["matched_surfaces"],
        json!([uk, us])
    );
    let base = created["word"]["forms"]["pos"][0]["forms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|form| form["form_type"] == "base")
        .expect("dictionary create should contain a base form");
    assert_eq!(base["regional_variants"]["mode"], "uk_us");
    assert_eq!(base["regional_variants"]["uk"]["spelling"], uk);
    assert_eq!(base["regional_variants"]["us"]["spelling"], us);
    assert_eq!(
        created["word"]["forms"]["pos"][0]["form_groups"][0]["dialect_rules"],
        json!({"spelling_mode": "distinguish", "phonetic_mode": "distinguish"})
    );
    assert_eq!(
        created["word"]["forms"]["pos"][0]["form_groups"][0]["scope"],
        "general"
    );
}

#[sqlx::test]
async fn v3_create_rejects_invalid_explicit_headwords_without_consuming_detection(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let surface = format!("v3invalid{}", admin_id.simple());
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let key = Uuid::now_v7();
    let (status, invalid) = historical_word(
        &state,
        &bearer,
        key,
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word",
            "headwords": {"mode": "unified", "common": "苹果"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    assert_eq!(invalid["code"], "invalid_headword");

    let (status, created) = historical_word(
        &state,
        &bearer,
        key,
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": "word",
            "headwords": {"mode": "unified", "common": surface}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
}

async fn search_component_targets(
    state: &AppState,
    bearer: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        state,
        Method::POST,
        &format!("{ROOT}/entries/component-targets/search"),
        bearer,
        None,
        Some(body),
    )
    .await
}

fn component_match_entry_ids(response: &Value) -> HashSet<String> {
    response["matches"]
        .as_array()
        .expect("matches 必须是数组")
        .iter()
        .map(|candidate| candidate["entry_id"].as_str().unwrap().to_owned())
        .collect()
}

/// 指向从未发布草稿目标的已解析成分：没有 `target_publication_id`。
fn resolved_draft_component_json(target: &Value, dialect: &str, literal: &str) -> Value {
    let mut component = resolved_component_json(target, Uuid::nil(), dialect, literal);
    component
        .as_object_mut()
        .unwrap()
        .remove("target_publication_id");
    component
}

/// 由已解析成分改成正文关联：去掉成分独有字段，补上句子区间。
fn text_link_json(component: &Value, segments: Value) -> Value {
    let mut link = component.clone();
    for field in [
        "state",
        "literal",
        "target_dialect",
        "target_form_type",
        "target_headword",
        "target_gloss",
    ] {
        link.as_object_mut().unwrap().remove(field);
    }
    link["source_segments"] = segments;
    link
}

/// 挂在 `owner` 首个词义下的例句，正文带人工关联。
fn sentence_with_text_links_json(owner: &Value, text: &str, text_links: Value) -> Value {
    json!({
        "id": Uuid::now_v7(),
        "level": "B1",
        "en_text": {
            "mode": "unified",
            "common": {
                "id": Uuid::now_v7(),
                "origin": "manual",
                "value": rich_text(text),
                "text_links": text_links
            }
        },
        "zh_text_id": Uuid::now_v7(),
        "zh_text": rich_text("测试译文。"),
        "links": [{
            "word_id": owner["word"]["id"],
            "sense_id": owner["word"]["meanings"]["pos"][0]["senses"][0]["id"],
            "role": "focus"
        }]
    })
}

/// 从未发布的草稿单词 harbour / harbor，另挂复数 harbours / harbors；词形与词义都已保存。
async fn create_unpublished_harbour_draft_with_plural(
    state: &AppState,
    pool: &PgPool,
    bearer: &str,
) -> (Value, Uuid) {
    let word_created = create_v3_with_complete_forms(state, pool, bearer).await;
    let entry_id = word_created["word"]["id"].as_str().unwrap().to_owned();
    let mut forms = word_created["word"]["forms"].clone();
    let plural_id = Uuid::now_v7();
    forms["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": plural_id,
            "form_type": "plural",
            "regional_variants": {
                "mode": "uk_us",
                "uk": {
                    "id": Uuid::now_v7(),
                    "dialect": "uk",
                    "spelling": "harbours",
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "/ˈhɑːbəz/",
                        "actual_pron": "hɑːbəz",
                        "style": "normal"
                    }]
                },
                "us": {
                    "id": Uuid::now_v7(),
                    "dialect": "us",
                    "spelling": "harbors",
                    "origin": "manual",
                    "pronunciations": [{
                        "id": Uuid::now_v7(),
                        "dict_phonetic": "/ˈhɑrbərz/",
                        "actual_pron": "hɑrbərz",
                        "style": "normal"
                    }]
                }
            }
        }));
    forms["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": Uuid::now_v7(), "form_id": plural_id}));
    let (_, forms_saved) = save_publishable_forms(
        state,
        bearer,
        &entry_id,
        word_created["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    let saved = save_v3_meanings(
        state,
        bearer,
        &forms_saved,
        complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone()),
    )
    .await;
    (saved, plural_id)
}

#[sqlx::test]
async fn referenced_form_deletion_saves_draft_but_requires_published_source_repair(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
        let bearer = token(&state, seed_admin(&pool).await);
        let (target, plural_id) =
            create_unpublished_harbour_draft_with_plural(&state, &pool, &bearer).await;
        let (status, target) = publish_reviewed_v3(&state, &bearer, &target).await;
        assert_eq!(status, StatusCode::CREATED, "{target}");
        let target_id = target["word"]["id"].as_str().unwrap();
        let target_uuid = Uuid::parse_str(target_id).unwrap();
        let old_publication = current_publication_id(&pool, target_uuid).await;
        let plural = target["word"]["forms"]["pos"][0]["forms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|form| form["id"] == json!(plural_id))
            .unwrap();
        let mut component = resolved_component_json(&target, old_publication, "uk", "harbours");
        component["target_form_id"] = json!(plural_id);
        component["target_variant_id"] = plural["regional_variants"]["uk"]["id"].clone();
        component["target_form_type"] = json!("plural");
        let link = text_link_json(
            &component,
            json!([{"start":0,"end":8,"surface":"harbours"}]),
        );
        let source = create_v3_phrase_with_sense_components(
            &state,
            &bearer,
            "harbours club",
            json!([component]),
        )
        .await;
        let mut meanings = writable_v3_meanings_with_links(&source);
        meanings["pos"][0]["senses"][0]["sentences"] = json!([sentence_with_text_links_json(
            &source,
            "harbours",
            json!([link])
        )]);
        let source = save_v3_meanings(&state, &bearer, &source, meanings).await;
        let (status, source) = publish_reviewed_v3(&state, &bearer, &source).await;
        assert_eq!(status, StatusCode::CREATED, "{source}");
        let source_id = Uuid::parse_str(source["word"]["id"].as_str().unwrap()).unwrap();
        let old_source_publication = current_publication_id(&pool, source_id).await;

        let mut forms = target["word"]["forms"].clone();
        forms["pos"][0]["forms"]
            .as_array_mut()
            .unwrap()
            .retain(|form| form["id"] != json!(plural_id));
        forms["pos"][0]["form_groups"][0]["members"]
            .as_array_mut()
            .unwrap()
            .retain(|member| member["form_id"] != json!(plural_id));
        let (_, saved) = save_publishable_forms(
            &state,
            &bearer,
            target_id,
            target["word"]["revision"].as_i64().unwrap(),
            "complete",
            forms,
        )
        .await;
        let saved = save_v3_meanings(&state, &bearer, &saved, writable_v3_meanings(&saved)).await;
        assert_eq!(
            saved["word"]["meanings"]["pos"][0]["senses"][0]["id"],
            target["word"]["meanings"]["pos"][0]["senses"][0]["id"]
        );
        let (status, live_candidates) = search_component_targets(
            &state,
            &bearer,
            json!({"schema_version":3,"q":"harbours","match":"exact"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{live_candidates}");
        assert!(
            live_candidates["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["entry_id"] == json!(target_uuid)),
            "草稿删除不能改变当前发布候选：{live_candidates}"
        );
        let impact = inbound_references_of(&state, &bearer, target_id).await;
        let refs = impact["items"].as_array().unwrap();
        assert_eq!(refs.len(), 4, "{impact}");
        assert!(
            refs.iter()
                .all(|item| item["stale"] == true && item["target"]["form_id"] == json!(plural_id)),
            "{impact}"
        );
        assert!(refs.iter().any(|item| item["kind"] == "draft_text_link"));
        let (status, rejected) = publish_ready_v3(&state, &bearer, &saved).await;
        assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
        assert_eq!(inbound_reference_conflict_items(&rejected).len(), 4);
        assert_eq!(
            current_publication_id(&pool, target_uuid).await,
            old_publication
        );

        let mut repaired = writable_v3_meanings_with_links(&source);
        repaired["pos"][0]["senses"][0]["component_usages"] = json!([]);
        repaired["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"] =
            json!([]);
        let repaired = save_v3_meanings(&state, &bearer, &source, repaired).await;
        let (status, still_blocked) = publish_ready_v3(&state, &bearer, &saved).await;
        assert_eq!(status, StatusCode::CONFLICT, "{still_blocked}");
        assert_eq!(inbound_reference_conflict_items(&still_blocked).len(), 2);
        let (status, repaired) = publish_reviewed_v3(&state, &bearer, &repaired).await;
        assert_eq!(status, StatusCode::CREATED, "{repaired}");
        let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
        assert_eq!(status, StatusCode::CREATED, "{published}");
        let (_, live_candidates) = search_component_targets(
            &state,
            &bearer,
            json!({"schema_version":3,"q":"harbours","match":"exact"}),
        )
        .await;
        assert!(
            live_candidates["matches"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["entry_id"] != json!(target_uuid))
        );
        let retired: bool = sqlx::query_scalar(
        "SELECT removed_from_draft_at IS NOT NULL FROM lexicon.nodes WHERE entry_id=$1 AND id=$2",
    )
    .bind(target_uuid)
    .bind(plural_id)
    .fetch_one(&pool)
    .await
    .unwrap();
        assert!(retired);
        let snapshot: Value =
            sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE id=$1")
                .bind(old_publication)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            snapshot["forms"]["pos"][0]["forms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|form| form["id"] == json!(plural_id))
        );
        // 历史快照可以回放，但不能被重新激活来绕过当前目标完整身份校验。
        let current_source_publication = current_publication_id(&pool, source_id).await;
        let (status, rejected) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/entries/{source_id}/publications/{old_source_publication}/rollback"),
            &bearer,
            Some(Uuid::now_v7()),
            Some(json!({
                "schema_version":3,"base_revision":repaired["word"]["revision"],
                "base_lifecycle_revision":repaired["word"]["lifecycle_revision"]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
        assert_eq!(
            current_publication_id(&pool, source_id).await,
            current_source_publication
        );
    })
    .await;
    assert_single_router(
        "referenced_form_deletion_saves_draft_but_requires_published_source_repair",
        router_stats,
    );
}

/// 把响应里的词义搬成可写形状，并去掉正文关联上服务端回填的只读字段（写请求禁止带）。
fn writable_v3_meanings_with_links(word: &Value) -> Value {
    let mut meanings = writable_v3_meanings(word);
    for pos in meanings["pos"].as_array_mut().into_iter().flatten() {
        for sense in pos["senses"].as_array_mut().into_iter().flatten() {
            for sentence in sense["sentences"].as_array_mut().into_iter().flatten() {
                let Some(links) = sentence["en_text"]["common"]["text_links"].as_array_mut() else {
                    continue;
                };
                for link in links {
                    let link = link.as_object_mut().unwrap();
                    link.remove("target_headword");
                    link.remove("target_gloss");
                }
            }
        }
    }
    meanings
}

async fn entry_revision(pool: &PgPool, entry_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id = $1")
        .bind(entry_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// 来源词条**当前发布版本**里某类出引用的锚点：(目标发布版本, 范围, 目标 revision)。
async fn current_sense_ref_anchors(
    pool: &PgPool,
    source_entry_id: Uuid,
    reference_kind: &str,
) -> Vec<(Option<Uuid>, String, i64)> {
    sqlx::query_as(
        r#"
        SELECT sense_ref.target_publication_id, sense_ref.target_content_scope, sense_ref.target_revision
        FROM lexicon.entry_publication_sense_refs sense_ref
        JOIN lexicon.entries source ON source.current_publication_id = sense_ref.publication_id
        WHERE sense_ref.entry_id = $1 AND sense_ref.reference_kind = $2
        ORDER BY sense_ref.target_sense_id
        "#,
    )
    .bind(source_entry_id)
    .bind(reference_kind)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn expanded_publication_forms(snapshot: &Value) -> Value {
    assert_eq!(snapshot["forms"]["forms_format"], "shared_v1");
    let forms: tsz_rust::lexicon::dto::DraftFormsStepContentV3 =
        serde_json::from_value(snapshot["forms"].clone()).unwrap();
    json!({"pos": forms.pos})
}

async fn current_publication_snapshot(pool: &PgPool, entry_id: Uuid) -> Value {
    sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE id = $1")
        .bind(current_publication_id(pool, entry_id).await)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn definition_links_discover_draft_words_and_phrases(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
        let bearer = token(&state, seed_admin(&pool).await);
        let word =
            create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
                .await;
        let phrase =
            create_v3_phrase_with_sense_components(&state, &bearer, "harbour club", json!([]))
                .await;
        for (draft, q, kind) in [
            (&word, "harbour", "word"),
            (&phrase, "harbour club", "phrase"),
        ] {
            let (status, found) = search_component_targets(
                &state,
                &bearer,
                json!({"schema_version":3,"q":q,"kind":kind,"match":"exact","include_drafts":true}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{found}");
            assert_eq!(
                component_match_entry_ids(&found),
                HashSet::from([draft["word"]["id"].as_str().unwrap().to_owned()])
            );
            assert!(
                found["matches"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|candidate| candidate.get("publication_id").is_none()
                        && !candidate["senses"].as_array().unwrap().is_empty()),
                "{found}"
            );
        }
        let (status, published) = publish_reviewed_v3(&state, &bearer, &word).await;
        assert_eq!(status, StatusCode::CREATED, "{published}");
        let query = json!({"schema_version":3,"q":"harbour","include_drafts":true});
        let (status, all) = search_component_targets(&state, &bearer, query.clone()).await;
        assert_eq!(status, StatusCode::OK, "{all}");
        let mut cursor = Value::Null;
        let mut paged = Vec::new();
        loop {
            let mut input = query.clone();
            input["page_size"] = json!(1);
            if !cursor.is_null() {
                input["cursor"] = cursor.clone();
            }
            let (status, page) = search_component_targets(&state, &bearer, input).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            paged.extend(page["matches"].as_array().unwrap().iter().cloned());
            assert!(paged.len() <= all["total"].as_u64().unwrap() as usize);
            cursor = page["next_cursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        assert_eq!(paged, *all["matches"].as_array().unwrap());
        assert!(
            paged
                .iter()
                .any(|candidate| candidate["publication_id"].is_string())
        );
        assert!(
            paged
                .iter()
                .any(|candidate| candidate.get("publication_id").is_none())
        );
        sqlx::query("UPDATE lexicon.entries SET archived_at=now() WHERE id=$1")
            .bind(Uuid::parse_str(phrase["word"]["id"].as_str().unwrap()).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let (_, found) = search_component_targets(&state, &bearer, query).await;
        assert!(
            !component_match_entry_ids(&found).contains(phrase["word"]["id"].as_str().unwrap())
        );
    })
    .await;
    assert_single_router(
        "definition_links_discover_draft_words_and_phrases",
        router_stats,
    );
}

#[sqlx::test]
async fn definition_links_allow_self_word_and_phrase_through_publication(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let word =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let phrase =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour club", json!([])).await;
    for source in [word, phrase] {
        let text = source["word"]["presentation"]["label"].as_str().unwrap();
        let link = text_link_json(
            &resolved_draft_component_json(&source, "uk", text),
            json!([{"start":0,"end":text.chars().count(),"surface":text}]),
        );
        let mut meanings = writable_v3_meanings(&source);
        meanings["pos"][0]["senses"][0]["definitions"][0]["content"] =
            rich_text("更新后的本词释义");
        let grammar_id = meanings["pos"][0]["grammar_structures"][0]["id"].clone();
        meanings["pos"][0]["senses"][0]["definitions"].as_array_mut().unwrap().push(json!({
            "id":Uuid::now_v7(),"level":"B1","grammar_structure_id":grammar_id,"definition_mode":"en_sentence",
            "content":{"mode":"unified","common":{"id":Uuid::now_v7(),"origin":"manual","value":rich_text(text),"text_links":[link]}}
        }));
        let saved = save_v3_meanings(&state, &bearer, &source, meanings).await;
        let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
        assert_eq!(status, StatusCode::CREATED, "{published}");
        let saved_link = &published["word"]["meanings"]["pos"][0]["senses"][0]["definitions"][1]["content"]
            ["common"]["text_links"][0];
        assert_eq!(saved_link["target_word_id"], source["word"]["id"]);
        assert_eq!(
            saved_link["target_sense_id"],
            source["word"]["meanings"]["pos"][0]["senses"][0]["id"]
        );
        assert!(saved_link.get("via_phrase").is_none());
        assert_eq!(saved_link["target_gloss"], "更新后的本词释义");
        assert!(saved_link.get("target_publication_id").is_none());
        let mut invalid = writable_v3_meanings(&published);
        let bad_link = &mut invalid["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["text_links"]
            [0];
        bad_link.as_object_mut().unwrap().remove("target_headword");
        bad_link.as_object_mut().unwrap().remove("target_gloss");
        bad_link["target_sense_id"] = json!(Uuid::now_v7());
        let (status, rejected) = save_v3_meanings_raw(
            &state,
            &bearer,
            published["word"]["id"].as_str().unwrap(),
            published["word"]["revision"].as_i64().unwrap(),
            invalid,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    }
}

async fn self_linked_definition_draft(state: &AppState, pool: &PgPool, bearer: &str) -> Value {
    let source =
        create_ready_v3_draft_with_sentences(state, pool, bearer, &["The harbour is calm."]).await;
    let link = text_link_json(
        &resolved_draft_component_json(&source, "uk", "harbour"),
        json!([{"start":0,"end":7,"surface":"harbour"}]),
    );
    let mut meanings = writable_v3_meanings(&source);
    let grammar_id = meanings["pos"][0]["grammar_structures"][0]["id"].clone();
    meanings["pos"][0]["senses"][0]["definitions"].as_array_mut().unwrap().push(json!({
        "id":Uuid::now_v7(),"level":"B1","grammar_structure_id":grammar_id,"definition_mode":"en_sentence",
        "content":{"mode":"unified","common":{"id":Uuid::now_v7(),"origin":"manual","value":rich_text("harbour"),"text_links":[link]}}
    }));
    save_v3_meanings(state, bearer, &source, meanings).await
}

#[sqlx::test]
async fn definition_links_self_references_block_destructive_form_edits(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let source = self_linked_definition_draft(&state, &pool, &bearer).await;
    let entry_id = source["word"]["id"].as_str().unwrap();
    let revision = source["word"]["revision"].as_i64().unwrap();
    let mut forms = source["word"]["forms"].clone();
    forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["id"] = json!(Uuid::now_v7());
    for (method, suffix) in [(Method::POST, "/impact"), (Method::PUT, "")] {
        let mut input = json!({"schema_version":3,"base_revision":revision,"content":forms});
        if method == Method::PUT {
            input["intent"] = json!("save");
        }
        let (status, rejected) = call(
            &state,
            method,
            &format!("{ROOT}/entries/{entry_id}/steps/forms{suffix}"),
            &bearer,
            None,
            Some(input),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
        assert_eq!(rejected["code"], "stable_node_id_changed");
    }
    let (status, fresh) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fresh}");
    assert_eq!(fresh["word"]["forms"], source["word"]["forms"]);
    assert_eq!(
        entry_revision(&pool, Uuid::parse_str(entry_id).unwrap()).await,
        revision
    );
    let inbound = inbound_references_of(&state, &bearer, entry_id).await;
    assert!(inbound["items"].as_array().unwrap().iter().any(|item| item["kind"] == "draft_text_link" && item["source"]["entry_id"] == entry_id));
}

#[sqlx::test]
async fn definition_links_self_preflight_rejects_stale_variants(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let source = self_linked_definition_draft(&state, &pool, &bearer).await;
    let entry_id = source["word"]["id"].as_str().unwrap();
    let mut meanings = source["word"]["meanings"].clone();
    meanings["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["text_links"][0]["target_variant_id"] =
        json!(Uuid::now_v7());
    sqlx::query("UPDATE lexicon.entry_editor_projection SET meanings=$2 WHERE entry_id=$1")
        .bind(Uuid::parse_str(entry_id).unwrap())
        .bind(meanings)
        .execute(&pool)
        .await
        .unwrap();
    let (status, validation) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/validate"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"base_revision":source["word"]["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validation}");
    assert_eq!(validation["valid"], false, "{validation}");
    assert!(
        validation["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["field"] == "text_links"),
        "{validation}"
    );
}

#[sqlx::test]
async fn definition_links_keep_changed_draft_spelling_until_matching_publication(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let (target, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "harbour club", json!([])).await;
    let mut forms = target["word"]["forms"].clone();
    forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"] = json!("harbour guild");
    let (status, target) = save_v3_forms_draft(
        &state,
        &bearer,
        target["word"]["id"].as_str().unwrap(),
        target["word"]["revision"].as_i64().unwrap(),
        forms,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{target}");
    let (_, found) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version":3,"q":"harbour guild","match":"exact","include_drafts":true}),
    )
    .await;
    assert!(!found["matches"].as_array().unwrap().is_empty(), "{found}");
    assert!(
        found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|candidate| candidate.get("publication_id").is_none())
    );
    let source =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["harbour guild"]).await;
    let link = text_link_json(
        &resolved_draft_component_json(&target, "uk", "harbour guild"),
        json!([{"start":0,"end":13,"surface":"harbour guild"}]),
    );
    let mut meanings = writable_v3_meanings(&source);
    meanings["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"] =
        json!([link]);
    let saved = save_v3_meanings(&state, &bearer, &source, meanings).await;
    let link = &saved["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]
        ["text_links"][0];
    assert!(link.get("target_publication_id").is_none(), "{link}");
    let (status, rejected) = publish_ready_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    let (status, published) = publish_reviewed_v3(&state, &bearer, &target).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let resaved = save_v3_meanings(
        &state,
        &bearer,
        &saved,
        writable_v3_meanings_with_links(&saved),
    )
    .await;
    assert_eq!(
        resaved["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"]
            [0]["target_publication_id"],
        json!(
            current_publication_id(
                &pool,
                Uuid::parse_str(target["word"]["id"].as_str().unwrap()).unwrap()
            )
            .await
        )
    );
}

#[sqlx::test]
async fn component_target_search_draft_only_excludes_deleted_published_senses(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let (published, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "harbour club", json!([])).await;
    let mut meanings = writable_v3_meanings(&published);
    let removed = meanings["pos"][0]["senses"][0].clone();
    fn renew_node_ids(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for key in ["id", "content_id", "zh_text_id"] {
                    if fields.contains_key(key) {
                        fields.insert(key.into(), json!(Uuid::now_v7()));
                    }
                }
                for value in fields.values_mut() {
                    renew_node_ids(value);
                }
            }
            Value::Array(items) => {
                for value in items {
                    renew_node_ids(value);
                }
            }
            _ => {}
        }
    }
    renew_node_ids(&mut meanings["pos"][0]["senses"][0]);
    save_v3_meanings(&state, &bearer, &published, meanings).await;

    let (status, legacy) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version":3,"q":"harbour club","match":"exact","include_drafts":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert!(
        legacy["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| candidate["senses"]
                .as_array()
                .unwrap()
                .iter()
                .any(|sense| sense["sense_id"] == removed["id"])),
        "发布快照仍保留已删词义：{legacy}"
    );

    let (status, current) = search_component_targets(
        &state, &bearer,
        json!({"schema_version":3,"q":"harbour club","match":"exact","draft_only":true,"page_size":1}),
    ).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert!(
        !current["matches"].as_array().unwrap().is_empty(),
        "{current}"
    );
    for candidate in current["matches"].as_array().unwrap() {
        assert!(candidate.get("publication_id").is_none(), "{candidate}");
        assert!(
            candidate["senses"]
                .as_array()
                .unwrap()
                .iter()
                .all(|sense| sense["sense_id"] != removed["id"]),
            "{candidate}"
        );
    }
    if let Some(cursor) = current["next_cursor"].as_str() {
        let (status, rejected) = search_component_targets(
            &state, &bearer,
            json!({"schema_version":3,"q":"harbour club","match":"exact","include_drafts":true,"page_size":1,"cursor":cursor}),
        ).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
        assert_eq!(rejected["field"], "cursor");
    }
}

#[sqlx::test]
async fn component_target_search_excludes_drafts_by_default_and_binds_search_scope(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    // 草稿由一位管理员创建，另一位来搜：缺省只返回已发布节点。
    let author_bearer = token(&state, seed_admin(&pool).await);
    let bearer = token(&state, seed_admin(&pool).await);
    let (draft, plural_id) =
        create_unpublished_harbour_draft_with_plural(&state, &pool, &author_bearer).await;
    let draft_entry_id = draft["word"]["id"].as_str().unwrap().to_owned();
    let (phrase_published, _) =
        create_published_v3_phrase(&state, &pool, &author_bearer, "harbour club", json!([])).await;
    let phrase_entry_id = phrase_published["word"]["id"].as_str().unwrap().to_owned();

    // 旧调用方（包含匹配、不含草稿）：只有已发布短语，每条候选照旧带 publication_id。
    let (status, found) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(
        component_match_entry_ids(&found),
        HashSet::from([phrase_entry_id.clone()]),
        "{found}"
    );
    assert!(
        found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|candidate| candidate["publication_id"].is_string()),
        "不传 include_drafts 时响应形状不变：{found}"
    );

    // 原形与屈折词形均不泄漏从未发布的草稿，创建者身份也不例外。
    for actor in [&author_bearer, &bearer] {
        for q in ["Harbour", "harbours"] {
            let (status, none) = search_component_targets(
                &state,
                actor,
                json!({"schema_version": 3, "q": q, "match": "exact"}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{none}");
            assert_eq!(none["matches"], json!([]));
            assert_eq!(none["total"], 0);
        }
    }
    for include_drafts in [false, true] {
        let (status, found) = search_component_targets(
            &state,
            &bearer,
            json!({"schema_version": 3, "q": "harbour", "include_drafts": include_drafts}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(
            component_match_entry_ids(&found).contains(&draft_entry_id),
            include_drafts
        );
    }

    let (status, published) = publish_reviewed_v3(&state, &author_bearer, &draft).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    // 发布后恢复原有等值归一化与具体词形/词义身份断言。
    let (status, exact) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "Harbour", "match": "exact"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exact}");
    assert_eq!(
        component_match_entry_ids(&exact),
        HashSet::from([draft_entry_id.clone()]),
        "{exact}"
    );
    assert_eq!(
        exact["total"].as_u64().unwrap(),
        exact["matches"].as_array().unwrap().len() as u64,
        "{exact}"
    );
    assert_eq!(exact["truncated"], false);
    // 夹具有两个原形、英美两侧变体，候选按 (原形 × 命中变体) 展开；每条来自发布快照。
    for candidate in exact["matches"].as_array().unwrap() {
        assert!(
            candidate["publication_id"].is_string(),
            "候选必须带 publication_id：{candidate}"
        );
        assert_eq!(candidate["kind"], "word");
        assert_eq!(candidate["matches"], json!([]));
        assert_eq!(candidate["matched_form_type"], "base");
        let senses = candidate["senses"].as_array().unwrap();
        assert!(
            !senses.is_empty(),
            "发布候选要带词义供级联第三层：{candidate}"
        );
        assert!(
            senses
                .iter()
                .all(|sense| sense["publication_id"] == candidate["publication_id"]),
            "{candidate}"
        );
    }

    // 屈折词形按同一套归一化等值命中原形词条，命中词形是复数。
    let (status, plural) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbours", "match": "exact"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plural}");
    assert_eq!(
        component_match_entry_ids(&plural),
        HashSet::from([draft_entry_id.clone()])
    );
    assert!(
        plural["matches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|candidate| {
                candidate["matched_form_id"] == json!(plural_id)
                    && candidate["matched_form_type"] == "plural"
            }),
        "{plural}"
    );

    // 包含匹配：两者均已发布，等于关键字的词条排在前缀命中的短语前。
    let (status, both) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{both}");
    let order = both["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["entry_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(order.first(), Some(&draft_entry_id), "{both}");
    assert!(order.contains(&phrase_entry_id), "{both}");

    // 游标绑定匹配方式与是否包含草稿。
    let (status, first) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "page_size": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let cursor = first["next_cursor"]
        .as_str()
        .expect("多条命中、每页一条应有下一页")
        .to_owned();
    let (status, rejected) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "match": "exact", "page_size": 1, "cursor": cursor}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert_eq!(rejected["field"], "cursor", "{rejected}");
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    let candidate = &first["matches"][0];
    // 旧版本对 [q, kind, match, entry_id] 做 SHA-256，排序键没有草稿标记。
    let legacy_cursor = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "context": "253cc123a09e488d1f235dbf2e1b97b1520ab73d98c9f322adc8a79c3527d13c",
            "after": [0, candidate["headword"], [
                candidate["entry_id"], candidate["pos_id"],
                candidate["base_form_id"], candidate["matched_variant_id"]
            ]]
        }))
        .unwrap(),
    );
    let (status, draft_page) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "page_size": 1, "include_drafts": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{draft_page}");
    let draft_cursor = draft_page["next_cursor"].as_str().unwrap();
    for (cursor, draft_mode) in [
        (legacy_cursor.as_str(), false),
        (cursor.as_str(), false),
        (draft_cursor, true),
    ] {
        for include_drafts in [None, Some(false), Some(true)] {
            let mut input = json!({
                "schema_version": 3, "q": "harbour", "page_size": 1, "cursor": cursor
            });
            if let Some(include_drafts) = include_drafts {
                input["include_drafts"] = json!(include_drafts);
            }
            let (status, page) = search_component_targets(&state, &bearer, input).await;
            if include_drafts.unwrap_or(false) == draft_mode {
                assert_eq!(status, StatusCode::OK, "{page}");
                assert_eq!(page["matches"], json!([both["matches"][1].clone()]));
                assert_eq!(
                    page["total"],
                    if draft_mode {
                        draft_page["total"].clone()
                    } else {
                        both["total"].clone()
                    }
                );
            } else {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{page}");
                assert_eq!(page["field"], "cursor", "{page}");
            }
        }
    }
    let decoded: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&cursor).unwrap()).unwrap();
    let legacy: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&legacy_cursor).unwrap()).unwrap();
    assert_eq!(decoded, legacy, "非草稿模式仍应生成旧版可读的游标");
    }).await;
    assert_single_router(
        "component_target_search_excludes_drafts_by_default_and_binds_search_scope",
        router_stats,
    );
}

#[sqlx::test]
async fn text_links_may_target_never_published_drafts_and_upgrade_after_the_target_publishes(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let author_bearer = token(&state, seed_admin(&pool).await);
    let bearer = token(&state, seed_admin(&pool).await);
    // 目标：另一位管理员的草稿单词 harbour，从未发布。
    let target = create_ready_v3_draft_with_sentences(
        &state,
        &pool,
        &author_bearer,
        &["The harbour is calm."],
    )
    .await;
    let target_entry_id = Uuid::parse_str(target["word"]["id"].as_str().unwrap()).unwrap();
    // 宿主：短语草稿，例句里把 harbour 关联到那份草稿。
    let host =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour side", json!([])).await;
    let host_entry_id = Uuid::parse_str(host["word"]["id"].as_str().unwrap()).unwrap();
    let link = text_link_json(
        &resolved_draft_component_json(&target, "uk", "harbour"),
        json!([{"start": 2, "end": 9, "surface": "harbour"}]),
    );
    let mut meanings = writable_v3_meanings(&host);
    meanings["pos"][0]["senses"][0]["sentences"] = json!([sentence_with_text_links_json(
        &host,
        "A harbour sentence.",
        json!([link])
    )]);
    let saved = save_v3_meanings(&state, &bearer, &host, meanings).await;
    let sentence = &saved["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0];
    let saved_link = &sentence["en_text"]["common"]["text_links"][0];
    assert!(
        saved_link.get("target_publication_id").is_none(),
        "草稿目标没有发布版本可填：{saved_link}"
    );
    assert_eq!(
        saved_link["target_headword"],
        target["word"]["presentation"]["label"]
    );
    assert_eq!(
        saved_link["target_gloss"],
        target["word"]["meanings"]["pos"][0]["senses"][0]["definitions"][0]["content"]["text"]
    );
    let association = sentence["associations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|association| association["origin"] == "manual")
        .expect("人工关联应投影到 associations");
    assert_eq!(association["target_word_id"], target["word"]["id"]);
    assert!(
        association.get("target_publication_id").is_none(),
        "{association}"
    );

    // 保存允许草稿依赖，单独发布拒绝未发布的具体文本目标，且不产生发布引用。
    let (status, rejected) = publish_ready_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(
        current_sense_ref_anchors(&pool, host_entry_id, "text_link")
            .await
            .is_empty()
    );
    let published = saved;

    // 目标发布后，宿主下一次保存由服务端补上目标当前发布版本，再发布即为 publication 范围。
    let (status, target_published) = publish_reviewed_v3(&state, &author_bearer, &target).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_publication = current_publication_id(&pool, target_entry_id).await;
    let resaved = save_v3_meanings(
        &state,
        &bearer,
        &published,
        writable_v3_meanings_with_links(&published),
    )
    .await;
    let upgraded = &resaved["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]
        ["text_links"][0];
    assert_eq!(
        upgraded["target_publication_id"],
        json!(target_publication),
        "{upgraded}"
    );
    let (status, republished) = publish_reviewed_v3(&state, &bearer, &resaved).await;
    assert_eq!(status, StatusCode::CREATED, "{republished}");
    assert_eq!(
        current_sense_ref_anchors(&pool, host_entry_id, "text_link").await,
        vec![(
            Some(target_publication),
            "publication".to_owned(),
            target_published["word"]["revision"].as_i64().unwrap()
        )]
    );
}

#[sqlx::test]
async fn text_links_to_draft_targets_reject_saving_after_the_target_sense_disappears(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let author_bearer = token(&state, seed_admin(&pool).await);
    let bearer = token(&state, seed_admin(&pool).await);
    let target = create_ready_v3_draft_with_sentences(
        &state,
        &pool,
        &author_bearer,
        &["The harbour is calm."],
    )
    .await;
    let host =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour side", json!([])).await;
    let link = text_link_json(
        &resolved_draft_component_json(&target, "uk", "harbour"),
        json!([{"start": 2, "end": 9, "surface": "harbour"}]),
    );
    let mut meanings = writable_v3_meanings(&host);
    meanings["pos"][0]["senses"][0]["sentences"] = json!([sentence_with_text_links_json(
        &host,
        "A harbour sentence.",
        json!([link])
    )]);
    let saved = save_v3_meanings(&state, &bearer, &host, meanings).await;

    // 目标作者把整套词义换掉：被关联的词义节点从草稿里移除。
    let replacement =
        complete_v3_meanings_fixture(target["word"]["forms"]["pos"][0]["pos_id"].clone());
    save_v3_meanings(&state, &author_bearer, &target, replacement).await;

    // 宿主再保存：草稿目标里已没有这个词义，422 且 issue 锚在 text_links。
    let (status, problem) = save_v3_meanings_raw(
        &state,
        &bearer,
        saved["word"]["id"].as_str().unwrap(),
        saved["word"]["revision"].as_i64().unwrap(),
        writable_v3_meanings_with_links(&saved),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(
        problem["field_issues"]
            .as_array()
            .is_some_and(|issues| issues.iter().any(|issue| issue["field"] == "text_links")),
        "{problem}"
    );
}

#[sqlx::test]
async fn phrase_components_may_target_never_published_drafts_and_upgrade_after_the_target_publishes(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let author_bearer = token(&state, seed_admin(&pool).await);
    let bearer = token(&state, seed_admin(&pool).await);
    let target = create_ready_v3_draft_with_sentences(
        &state,
        &pool,
        &author_bearer,
        &["The harbour is calm."],
    )
    .await;
    let target_entry_id = Uuid::parse_str(target["word"]["id"].as_str().unwrap()).unwrap();
    let component = resolved_draft_component_json(&target, "uk", "harbour");
    let saved =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour side", json!([component]))
            .await;
    let host_entry_id = Uuid::parse_str(saved["word"]["id"].as_str().unwrap()).unwrap();
    let usage = &saved["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0];
    assert_eq!(usage["state"], "resolved", "{usage}");
    assert_eq!(usage["target_word_id"], target["word"]["id"]);
    assert!(
        usage.get("target_publication_id").is_none(),
        "草稿目标没有发布版本可填：{usage}"
    );

    // 目标作者改了释义文案：草稿目标是活的，宿主重存不被「文案不一致」拒掉，成分文案由服务端刷新。
    let mut retitled = writable_v3_meanings(&target);
    retitled["pos"][0]["senses"][0]["definitions"][0]["content"] = rich_text("码头");
    let target = save_v3_meanings(&state, &author_bearer, &target, retitled).await;
    let refreshed = save_v3_meanings(&state, &bearer, &saved, writable_v3_meanings(&saved)).await;
    let refreshed_usage =
        &refreshed["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0];
    assert_eq!(refreshed_usage["target_gloss"], "码头", "{refreshed_usage}");
    assert!(
        refreshed_usage.get("target_publication_id").is_none(),
        "{refreshed_usage}"
    );

    let (status, rejected) = publish_ready_v3(&state, &bearer, &refreshed).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(
        rejected
            .to_string()
            .contains("phrase_component_target_unavailable"),
        "{rejected}"
    );
    assert!(
        current_sense_ref_anchors(&pool, host_entry_id, "phrase_component")
            .await
            .is_empty()
    );
    let published = refreshed;

    let (status, target_published) = publish_reviewed_v3(&state, &author_bearer, &target).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_publication = current_publication_id(&pool, target_entry_id).await;
    let resaved = save_v3_meanings(
        &state,
        &bearer,
        &published,
        writable_v3_meanings_with_links(&published),
    )
    .await;
    assert_eq!(
        resaved["word"]["meanings"]["pos"][0]["senses"][0]["component_usages"][0]["target_publication_id"],
        json!(target_publication),
        "{resaved}"
    );
    let (status, republished) = publish_reviewed_v3(&state, &bearer, &resaved).await;
    assert_eq!(status, StatusCode::CREATED, "{republished}");
    assert_eq!(
        current_sense_ref_anchors(&pool, host_entry_id, "phrase_component").await,
        vec![(
            Some(target_publication),
            "publication".to_owned(),
            target_published["word"]["revision"].as_i64().unwrap()
        )]
    );
}

// ---- 入站引用守卫（被引用节点保护）----

/// 按影响预览的结果拼词形保存请求：有确认 token 就带上（与 save_v3_forms_after_impact 同一套）。
fn forms_input_after_impact(
    impact: &Value,
    base_revision: i64,
    intent: &str,
    content: Value,
) -> Value {
    let mut input = json!({
        "schema_version": 3,
        "base_revision": base_revision,
        "intent": intent,
        "content": content
    });
    if let Some(token) = impact["confirmation_token"].as_str() {
        input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["impact_confirmation_token"].as_str() {
        input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["surface_confirmation_token"].as_str() {
        input["confirmed_surface_match_token"] = json!(token);
    }
    input
}

async fn preview_v3_forms_impact(
    state: &AppState,
    bearer: &str,
    entry_id: &str,
    base_revision: i64,
    content: &Value,
) -> Value {
    let (status, impact) = call(
        state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "content": content
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    impact
}

async fn save_v3_forms_raw(
    state: &AppState,
    bearer: &str,
    entry_id: &str,
    input: Value,
) -> (StatusCode, Value) {
    call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        bearer,
        None,
        Some(input),
    )
    .await
}

async fn inbound_references_of(state: &AppState, bearer: &str, entry_id: &str) -> Value {
    let (status, body) = call(
        state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}/inbound-references"),
        bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// `nodes` 里某个节点的 (node_type, total)。
fn node_total<'a>(body: &'a Value, node_id: &Value) -> Option<(&'a str, u64)> {
    body["nodes"]
        .as_array()?
        .iter()
        .find(|node| node["node_id"] == *node_id)
        .map(|node| {
            (
                node["node_type"].as_str().unwrap(),
                node["total"].as_u64().unwrap(),
            )
        })
}

/// 另起词面的单词草稿（避开同形词标注门）：词形完整，首条词义带一条关联。
async fn create_v3_word_with_relation(
    state: &AppState,
    bearer: &str,
    surface: &str,
    relation: Value,
) -> Value {
    let entry_id = create_legacy_v3_empty_skeleton(state, bearer, surface).await;
    let (_, forms_saved) = save_publishable_forms(
        state,
        bearer,
        &entry_id.to_string(),
        1,
        "complete",
        v3_forms_fixture_for(surface),
    )
    .await;
    let mut content =
        complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone());
    content["pos"][0]["senses"][0]["relations"] = json!([relation]);
    save_v3_meanings(state, bearer, &forms_saved, content).await
}

async fn archive_v3_entry(state: &AppState, bearer: &str, word: &Value) {
    let (status, archived) = call(
        state,
        Method::POST,
        &format!(
            "{ROOT}/entries/{}/archive",
            word["word"]["id"].as_str().unwrap()
        ),
        bearer,
        Some(Uuid::now_v7()),
        Some(json!({
            "base_revision": word["word"]["revision"],
            "base_lifecycle_revision": word["word"]["lifecycle_revision"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
}

/// 读接口：别人草稿的关联词与短语草稿的成分用词都指向本词条草稿节点；
/// 已归档来源不算；`nodes` 是按节点的完整计数。
#[sqlx::test]
async fn inbound_references_list_draft_relations_and_draft_components_with_node_counts(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let target_id = target["word"]["id"].as_str().unwrap().to_owned();
    let target_uuid = Uuid::parse_str(&target_id).unwrap();
    let target_pos_id = target["word"]["forms"]["pos"][0]["pos_id"].clone();
    let target_form = &target["word"]["forms"]["pos"][0]["forms"][0];
    let target_form_id = target_form["id"].clone();
    let target_variant_id = target_form["regional_variants"]["uk"]["id"].clone();
    let target_sense_id = target["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();

    let relation_id = Uuid::now_v7();
    let relation_source = create_v3_word_with_relation(
        &state,
        &bearer,
        "wharf",
        json!({
            "id": relation_id, "relation": "synonym", "score": "80.00",
            "target_word_id": target_id, "target_sense_id": target_sense_id
        }),
    )
    .await;
    let archived_source = create_v3_word_with_relation(
        &state,
        &bearer,
        "haven",
        json!({
            "id": Uuid::now_v7(), "relation": "antonym", "score": "60.00",
            "target_word_id": target_id, "target_sense_id": target_sense_id
        }),
    )
    .await;
    archive_v3_entry(&state, &bearer, &archived_source).await;
    let component = resolved_draft_component_json(&target, "uk", "harbour");
    let component_id = Uuid::parse_str(component["id"].as_str().unwrap()).unwrap();
    let phrase =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour side", json!([component]))
            .await;

    let body = inbound_references_of(&state, &bearer, &target_id).await;
    assert_eq!(body["entry_id"], json!(target_id));
    assert_eq!(
        body["revision"],
        json!(entry_revision(&pool, target_uuid).await)
    );
    assert_eq!(body["truncated"], false);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "已归档来源的关联不该出现：{body}");
    assert!(
        items
            .iter()
            .all(|item| item["source"]["entry_id"] != archived_source["word"]["id"]),
        "{body}"
    );

    // 都成立时按类型排：草稿关联在成分用词之前。
    let relation = &items[0];
    assert_eq!(
        relation["id"],
        json!(format!("draft_relation:{relation_id}"))
    );
    assert_eq!(relation["kind"], "draft_relation");
    assert_eq!(relation["stale"], false);
    assert_eq!(
        relation["target"],
        json!({"pos_id": target_pos_id, "sense_id": target_sense_id})
    );
    assert_eq!(
        relation["source"]["entry_id"],
        relation_source["word"]["id"]
    );
    assert_eq!(relation["source"]["node_id"], json!(relation_id));
    assert_eq!(relation["source"]["relation_type"], "synonym");
    assert_eq!(
        relation["source"]["sense_id"],
        relation_source["word"]["meanings"]["pos"][0]["senses"][0]["id"]
    );
    assert_eq!(relation["source"]["sense_gloss"], "港口");
    assert_eq!(
        relation["source"]["entry_headword"],
        relation_source["word"]["presentation"]["label"]
    );
    assert_eq!(relation["source"]["entry_kind"], "word");
    assert_eq!(relation["source"]["entry_status"], "draft");

    let component_item = &items[1];
    assert_eq!(
        component_item["id"],
        json!(format!("phrase_component:{component_id}"))
    );
    assert_eq!(component_item["kind"], "phrase_component");
    assert_eq!(component_item["stale"], false);
    assert_eq!(
        component_item["target"],
        json!({
            "pos_id": target_pos_id,
            "base_form_id": target_form_id,
            "form_id": target_form_id,
            "variant_id": target_variant_id,
            "sense_id": target_sense_id
        })
    );
    assert_eq!(component_item["source"]["entry_id"], phrase["word"]["id"]);
    assert_eq!(component_item["source"]["node_id"], json!(component_id));
    assert_eq!(
        component_item["source"]["sense_id"],
        phrase["word"]["meanings"]["pos"][0]["senses"][0]["id"]
    );
    assert_eq!(component_item["source"]["sense_gloss"], "港口");
    assert_eq!(
        component_item["source"]["entry_headword"],
        phrase["word"]["presentation"]["label"]
    );
    assert_eq!(component_item["source"]["entry_kind"], "phrase");
    assert_eq!(component_item["source"]["entry_status"], "draft");

    // 关联只保护词义（及其所属词性）；成分保护 pos / 原形 / 变体 / 词义，原形与词形同节点只计一次。
    assert_eq!(body["nodes"].as_array().unwrap().len(), 4, "{body}");
    assert_eq!(node_total(&body, &target_pos_id), Some(("pos", 2)));
    assert_eq!(node_total(&body, &target_form_id), Some(("form", 1)));
    assert_eq!(node_total(&body, &target_variant_id), Some(("variant", 1)));
    assert_eq!(node_total(&body, &target_sense_id), Some(("sense", 2)));
}

/// 发布与草稿是不同生命周期的活跃来源；固定历史快照不能隐藏当前草稿的引用影响。
#[sqlx::test]
async fn inbound_references_include_complete_published_and_draft_component_targets(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, target_published) = publish_reviewed_v3(&state, &bearer, &target).await;
    assert_eq!(status, StatusCode::CREATED, "{target_published}");
    let target_id = target_published["word"]["id"].as_str().unwrap().to_owned();
    let target_publication_id =
        current_publication_id(&pool, Uuid::parse_str(&target_id).unwrap()).await;
    let target_pos_id = target_published["word"]["forms"]["pos"][0]["pos_id"].clone();
    let target_sense_id = target_published["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();

    let component =
        resolved_component_json(&target_published, target_publication_id, "uk", "harbour");
    let component_id = Uuid::parse_str(component["id"].as_str().unwrap()).unwrap();
    let phrase =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour side", json!([component]))
            .await;
    let (status, phrase_published) = publish_reviewed_v3(&state, &bearer, &phrase).await;
    assert_eq!(status, StatusCode::CREATED, "{phrase_published}");
    let phrase_publication_id = current_publication_id(
        &pool,
        Uuid::parse_str(phrase_published["word"]["id"].as_str().unwrap()).unwrap(),
    )
    .await;

    let body = inbound_references_of(&state, &bearer, &target_id).await;
    assert_eq!(body["revision"], target_published["word"]["revision"]);
    assert_eq!(body["truncated"], false);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "发布和草稿成分均应显示完整影响：{body}");
    let reference = items
        .iter()
        .find(|item| item["kind"] == "publication_sense_ref")
        .unwrap();
    assert_eq!(
        reference["id"],
        json!(format!(
            "publication_sense_ref:{phrase_publication_id}:{component_id}:{}",
            target_sense_id.as_str().unwrap()
        ))
    );
    assert_eq!(reference["kind"], "publication_sense_ref");
    assert_eq!(reference["stale"], false);
    assert_eq!(reference["target"]["pos_id"], target_pos_id);
    assert_eq!(reference["target"]["sense_id"], target_sense_id);
    let form = &target_published["word"]["forms"]["pos"][0]["forms"][0];
    assert_eq!(reference["target"]["base_form_id"], form["id"]);
    assert_eq!(reference["target"]["form_id"], form["id"]);
    assert_eq!(
        reference["target"]["variant_id"],
        form["regional_variants"]["uk"]["id"]
    );
    assert_eq!(
        reference["source"]["entry_id"],
        phrase_published["word"]["id"]
    );
    assert_eq!(
        reference["source"]["publication_id"],
        json!(phrase_publication_id)
    );
    assert_eq!(reference["source"]["node_id"], json!(component_id));
    assert_eq!(reference["source"]["reference_kind"], "phrase_component");
    assert!(
        reference["source"].get("sense_id").is_none(),
        "发布引用不记来源词义：{reference}"
    );
    assert_eq!(
        reference["source"]["entry_headword"],
        phrase_published["word"]["presentation"]["label"]
    );
    assert_eq!(reference["source"]["entry_kind"], "phrase");
    assert_eq!(reference["source"]["entry_status"], "published");
    assert_eq!(body["nodes"].as_array().unwrap().len(), 4, "{body}");
    assert_eq!(node_total(&body, &target_pos_id), Some(("pos", 2)));
    assert_eq!(node_total(&body, &target_sense_id), Some(("sense", 2)));
}

/// 草稿允许删除目标词义；影响列表保留失效来源，来源归档后依赖消失。
#[sqlx::test]
async fn v3_draft_target_edits_retain_stale_components_until_source_repair(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let target_id = target["word"]["id"].as_str().unwrap().to_owned();
    let target_uuid = Uuid::parse_str(&target_id).unwrap();
    let base_revision = target["word"]["revision"].as_i64().unwrap();
    let target_pos_id = target["word"]["forms"]["pos"][0]["pos_id"].clone();
    let target_form = &target["word"]["forms"]["pos"][0]["forms"][0];
    let target_sense_id = target["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    let component = resolved_draft_component_json(&target, "uk", "harbour");
    let component_id = Uuid::parse_str(component["id"].as_str().unwrap()).unwrap();
    let phrase =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour side", json!([component]))
            .await;

    // 1. TASK#58：改词形类型不再让成分引用失效（保护式放开）——影响预览不再列出被破坏的引用。
    let mut retyped = target["word"]["forms"].clone();
    retyped["pos"][0]["forms"][0]["form_type"] = json!("plural");
    let impact =
        preview_v3_forms_impact(&state, &bearer, &target_id, base_revision, &retyped).await;
    assert!(
        impact.get("blocked_references").is_none(),
        "改词形类型不再破坏成分引用：{impact}"
    );

    // 2. 照样提交：放行，revision 前进。
    let (status, retyped_saved) = save_v3_forms_raw(
        &state,
        &bearer,
        &target_id,
        forms_input_after_impact(&impact, base_revision, "save", retyped),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retyped_saved}");
    assert_eq!(
        retyped_saved["word"]["forms"]["pos"][0]["forms"][0]["form_type"],
        "plural"
    );
    let base_revision = retyped_saved["word"]["revision"].as_i64().unwrap();

    // 3. 草稿允许替换词义，来源引用保留并被标识为失效。
    let replacement = complete_v3_meanings_fixture(target_pos_id.clone());
    let (status, problem) = save_v3_meanings_raw(
        &state,
        &bearer,
        &target_id,
        base_revision,
        replacement.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{problem}");
    let impact = inbound_references_of(&state, &bearer, &target_id).await;
    let references = impact["items"].as_array().unwrap();
    assert_eq!(references.len(), 1, "{impact}");
    assert_eq!(references[0]["kind"], "phrase_component");
    assert_eq!(references[0]["stale"], true);
    assert_eq!(references[0]["target"]["sense_id"], target_sense_id);
    assert_eq!(references[0]["target"]["form_id"], json!(target_form["id"]));
    assert_eq!(references[0]["source"]["node_id"], json!(component_id));
    assert_eq!(entry_revision(&pool, target_uuid).await, base_revision + 1);
    archive_v3_entry(&state, &bearer, &phrase).await;
    let cleared = inbound_references_of(&state, &bearer, &target_id).await;
    assert!(cleared["items"].as_array().unwrap().is_empty(), "{cleared}");
}

/// 草稿保存不锁入站来源；发布遇到来源锁忙返回可重试冲突，引用修复须先发布来源。
#[sqlx::test]
async fn v3_draft_deletion_defers_busy_source_and_reference_checks_until_publish(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let word_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let mut two_senses = writable_v3_meanings(&word_draft);
    let mut spare = two_senses["pos"][0]["senses"][0].clone();
    spare["id"] = json!(Uuid::now_v7());
    spare["definitions"][0]["id"] = json!(Uuid::now_v7());
    spare["definitions"][0]["content_id"] = json!(Uuid::now_v7());
    spare["definitions"][0]["content"] = rich_text("备用词义");
    spare["sentences"] = json!([]);
    two_senses["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(spare);
    let word_saved = save_v3_meanings(&state, &bearer, &word_draft, two_senses).await;
    let (status, word_published) = publish_reviewed_v3(&state, &bearer, &word_saved).await;
    assert_eq!(status, StatusCode::CREATED, "{word_published}");
    let word_id = word_published["word"]["id"].as_str().unwrap().to_owned();
    let word_uuid = Uuid::parse_str(&word_id).unwrap();
    let word_publication_id = current_publication_id(&pool, word_uuid).await;
    let component = resolved_component_json(&word_published, word_publication_id, "uk", "busy");
    let component_id = Uuid::parse_str(component["id"].as_str().unwrap()).unwrap();
    let phrase =
        create_v3_phrase_with_sense_components(&state, &bearer, "busy phrase", json!([component]))
            .await;
    let (status, phrase_published) = publish_reviewed_v3(&state, &bearer, &phrase).await;
    assert_eq!(status, StatusCode::CREATED, "{phrase_published}");
    let phrase_uuid = Uuid::parse_str(phrase_published["word"]["id"].as_str().unwrap()).unwrap();

    let base_revision = word_published["word"]["revision"].as_i64().unwrap();
    let mut without_referenced_sense = writable_v3_meanings(&word_published);
    let spare = without_referenced_sense["pos"][0]["senses"][1].clone();
    without_referenced_sense["pos"][0]["senses"] = json!([spare]);

    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM lexicon.entries WHERE id = $1 FOR UPDATE")
        .bind(phrase_uuid)
        .execute(&mut *held)
        .await
        .unwrap();
    let (status, saved) = save_v3_meanings_raw(
        &state,
        &bearer,
        &word_id,
        base_revision,
        without_referenced_sense,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "草稿不应锁引用来源：{saved}");
    assert_eq!(
        current_publication_id(&pool, word_uuid).await,
        word_publication_id
    );
    let (status, busy) = publish_ready_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CONFLICT, "{busy}");
    assert_eq!(busy["code"], "reference_conflict", "{busy}");
    assert!(
        busy["meta"]["inbound_references"].is_null(),
        "锁忙不该冒充引用清单：{busy}"
    );
    held.rollback().await.unwrap();

    let (status, blocked) = publish_ready_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    let references = inbound_reference_conflict_items(&blocked);
    assert_eq!(references.len(), 2, "{blocked}");
    assert!(
        references
            .iter()
            .all(|item| item["source"]["node_id"] == json!(component_id))
    );
    assert_eq!(entry_revision(&pool, word_uuid).await, base_revision + 1);
    assert_eq!(
        current_publication_id(&pool, word_uuid).await,
        word_publication_id
    );
    let mut repaired_meanings = writable_v3_meanings(&phrase_published);
    repaired_meanings["pos"][0]["senses"][0]["component_usages"] = json!([]);
    let repaired_source =
        save_v3_meanings(&state, &bearer, &phrase_published, repaired_meanings).await;
    let (status, still_blocked) = publish_ready_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CONFLICT, "{still_blocked}");
    assert_eq!(inbound_reference_conflict_items(&still_blocked).len(), 1);
    let (status, repaired_publication) =
        publish_reviewed_v3(&state, &bearer, &repaired_source).await;
    assert_eq!(status, StatusCode::CREATED, "{repaired_publication}");
    let (status, target_publication) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{target_publication}");
    assert_ne!(
        current_publication_id(&pool, word_uuid).await,
        word_publication_id
    );
}

#[sqlx::test]
async fn component_target_search_is_independent_of_generation_and_repair_preserves_state(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let (published, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "time being", json!([])).await;
    let entry_id = published["word"]["id"].as_str().unwrap().to_owned();

    sqlx::query("DELETE FROM lexicon.sentence_discovery_generation")
        .execute(&pool)
        .await
        .unwrap();
    let body = json!({"schema_version": 3, "q": "time", "page_size": 50});
    let (status, found) = search_component_targets(&state, &bearer, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert!(component_match_entry_ids(&found).contains(&entry_id));

    const REPAIR: &str = include_str!(
        "../migrations/20260906170000_repair_missing_sentence_discovery_generation.up.sql"
    );
    sqlx::raw_sql(REPAIR).execute(&pool).await.unwrap();
    let generation_query = "SELECT generation, last_txid FROM lexicon.sentence_discovery_generation WHERE singleton = TRUE";
    let repaired: (i64, Option<i64>) = sqlx::query_as(generation_query)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(repaired.0 > 1);
    assert_eq!(repaired.1, None);

    let (status, found) = search_component_targets(&state, &bearer, body).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert!(component_match_entry_ids(&found).contains(&entry_id));

    // The existing statement trigger must still bump once per transaction.
    let mut tx = pool.begin().await.unwrap();
    for _ in 0..2 {
        sqlx::query("UPDATE lexicon.surface_sources SET event_offset = event_offset WHERE FALSE")
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let bumped: (i64, Option<i64>) = sqlx::query_as(generation_query)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(bumped.0, repaired.0 + 1);
    assert!(bumped.1.is_some());

    sqlx::raw_sql(REPAIR).execute(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260906170000_repair_missing_sentence_discovery_generation.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let retained: (i64, Option<i64>) = sqlx::query_as(generation_query)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        retained, bumped,
        "reapply/rollback must preserve healthy state"
    );
}

/// 清库口径 `TRUNCATE lexicon.*` 会连带清掉发现代数单例，迁移不重跑；
/// 之后第一次保存或发布写词面时必须补回，发现接口随之恢复。
#[sqlx::test]
async fn surface_writes_rebuild_missing_discovery_generation(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let (published, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "time being", json!([])).await;
    let published_id = published["word"]["id"].as_str().unwrap().to_owned();
    let (draft_id, forms) = create_v3_phrase_draft(&state, &bearer, "time out").await;
    let generation_query = "SELECT generation, last_txid FROM lexicon.sentence_discovery_generation WHERE singleton = TRUE";
    let (before, _): (i64, Option<i64>) = sqlx::query_as(generation_query)
        .fetch_one(&pool)
        .await
        .unwrap();
    let search_body = json!({"schema_version": 3, "q": "time", "page_size": 50});
    sqlx::query("DELETE FROM lexicon.sentence_discovery_generation")
        .execute(&pool)
        .await
        .unwrap();
    // 保存草稿写 draft 词面即补回；水位取新时间戳，不回到 1 复用旧游标版本。
    let (_, forms_saved) =
        save_publishable_forms(&state, &bearer, &draft_id, 1, "complete", forms).await;
    let saved: Option<(i64, Option<i64>)> = sqlx::query_as(generation_query)
        .fetch_optional(&pool)
        .await
        .unwrap();
    let (saved_generation, saved_txid) = saved.expect("保存草稿应补回发现代数单例");
    assert!(saved_generation > before, "{saved_generation} <= {before}");
    assert!(saved_txid.is_some());

    let (status, found) = search_component_targets(&state, &bearer, search_body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert!(
        component_match_entry_ids(&found).contains(&published_id),
        "{found}"
    );

    let (status, meanings_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{draft_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": forms_saved["word"]["revision"],
            "intent": "complete",
            "content":
                phrase_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone())
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_saved}");

    // 发布写 current_publication 词面，同样能补回。
    sqlx::query("DELETE FROM lexicon.sentence_discovery_generation")
        .execute(&pool)
        .await
        .unwrap();
    let (status, republished) = publish_reviewed_v3(&state, &bearer, &meanings_saved).await;
    assert_eq!(status, StatusCode::CREATED, "{republished}");
    let published_generation: Option<(i64, Option<i64>)> = sqlx::query_as(generation_query)
        .fetch_optional(&pool)
        .await
        .unwrap();
    let (published_generation, _) = published_generation.expect("发布应补回发现代数单例");
    assert!(
        published_generation > saved_generation,
        "{published_generation} <= {saved_generation}"
    );

    let (status, found) = search_component_targets(&state, &bearer, search_body).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    let found_ids = component_match_entry_ids(&found);
    assert!(
        found_ids.contains(&published_id) && found_ids.contains(&draft_id),
        "{found}"
    );
}

#[sqlx::test]
async fn component_target_search_matches_published_surfaces_and_hides_drafts_and_archived(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
        let admin_id = seed_admin(&pool).await;
        let bearer = token(&state, admin_id);

        // 已发布单词 harbour/harbor，另挂一条复数 harbours/harbors：屈折词形也进 surface_sources，
        // 搜 "harbours" 应当命中同一个原形词条。
        let word_created = create_v3_with_complete_forms(&state, &pool, &bearer).await;
        let word_entry_id = word_created["word"]["id"].as_str().unwrap().to_owned();
        let mut forms = word_created["word"]["forms"].clone();
        let base_form_id = forms["pos"][0]["forms"][0]["id"].clone();
        let plural_id = Uuid::now_v7();
        forms["pos"][0]["forms"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": plural_id,
                "form_type": "plural",
                "regional_variants": {
                    "mode": "uk_us",
                    "uk": {
                        "id": Uuid::now_v7(),
                        "dialect": "uk",
                        "spelling": "harbours",
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ˈhɑːbəz/",
                            "actual_pron": "hɑːbəz",
                            "style": "normal"
                        }]
                    },
                    "us": {
                        "id": Uuid::now_v7(),
                        "dialect": "us",
                        "spelling": "harbors",
                        "origin": "manual",
                        "pronunciations": [{
                            "id": Uuid::now_v7(),
                            "dict_phonetic": "/ˈhɑrbərz/",
                            "actual_pron": "hɑrbərz",
                            "style": "normal"
                        }]
                    }
                }
            }));
        forms["pos"][0]["form_groups"][0]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": Uuid::now_v7(), "form_id": plural_id}));
        let (_, forms_saved) = save_publishable_forms(
            &state,
            &bearer,
            &word_entry_id,
            word_created["word"]["revision"].as_i64().unwrap(),
            "complete",
            forms,
        )
        .await;
        let meanings_saved = save_v3_meanings(
            &state,
            &bearer,
            &forms_saved,
            complete_v3_meanings_fixture(forms_saved["word"]["forms"]["pos"][0]["pos_id"].clone()),
        )
        .await;
        let (status, word_published) = publish_reviewed_v3(&state, &bearer, &meanings_saved).await;
        assert_eq!(status, StatusCode::CREATED, "{word_published}");

        let (phrase_published, _) =
            create_published_v3_phrase(&state, &pool, &bearer, "harbour club", json!([])).await;
        let phrase_entry_id = phrase_published["word"]["id"].as_str().unwrap().to_owned();

        // 草稿：只保存词形步，不发布。成分关联要存 target_publication_id，草稿没有发布快照。
        let (draft_entry_id, draft_forms) =
            create_v3_phrase_draft(&state, &bearer, "harbour sketch").await;
        save_publishable_forms(&state, &bearer, &draft_entry_id, 1, "complete", draft_forms).await;

        // 已发布后归档：surface 行还在，但 entry.archived_at 已非空。
        let (archived_published, _) =
            create_published_v3_phrase(&state, &pool, &bearer, "harbour attic", json!([])).await;
        let archived_entry_id = archived_published["word"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (status, archived) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/entries/{archived_entry_id}/archive"),
            &bearer,
            Some(Uuid::now_v7()),
            Some(json!({
                "base_revision": archived_published["word"]["revision"],
                "base_lifecycle_revision": archived_published["word"]["lifecycle_revision"],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "归档失败：{archived}");

        let (status, found) = search_component_targets(
            &state,
            &bearer,
            json!({"schema_version": 3, "q": "harbour"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["schema_version"], 3);
        assert_eq!(found["truncated"], false);
        let entry_ids = component_match_entry_ids(&found);
        assert_eq!(
            found["total"].as_u64().unwrap(),
            found["matches"].as_array().unwrap().len() as u64,
            "未截断时 total 就是返回条数：{found}"
        );
        assert!(
            entry_ids.contains(&word_entry_id) && entry_ids.contains(&phrase_entry_id),
            "已发布的单词与短语都该命中：{found}"
        );
        assert!(
            !entry_ids.contains(&draft_entry_id),
            "草稿不得进成分目标候选：{found}"
        );
        assert!(
            !entry_ids.contains(&archived_entry_id),
            "归档词条不得进成分目标候选：{found}"
        );

        let word_candidate = found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|candidate| candidate["entry_id"] == json!(word_entry_id))
            .expect("单词候选应在结果里");
        assert_eq!(word_candidate["kind"], "word");
        assert_eq!(
            word_candidate["matches"],
            json!([]),
            "关键字检索没有句子区间，候选不得带命中证据：{word_candidate}"
        );
        assert!(
            !word_candidate["senses"].as_array().unwrap().is_empty(),
            "候选必须带词义供级联第三层：{word_candidate}"
        );
        let candidate_forms = word_candidate["forms"].as_array().unwrap();
        assert!(
            candidate_forms
                .iter()
                .any(|form| form["form_id"] == json!(plural_id)),
            "词形清单应覆盖该词性下全部词形：{word_candidate}"
        );
        assert!(
            candidate_forms.iter().all(|form| form["base_form_ids"]
                .as_array()
                .is_some_and(|ids| !ids.is_empty())),
            "V3 目标的每个词形都必须自带 base_form_ids：{word_candidate}"
        );
        assert!(
            candidate_forms.iter().any(|form| form["base_form_ids"]
                .as_array()
                .unwrap()
                .contains(&base_form_id)),
            "复数应指回同组原形：{word_candidate}"
        );

        // 屈折词形：搜 "harbours" 命中的仍是原形词条本身。
        let (status, inflected) = search_component_targets(
            &state,
            &bearer,
            json!({"schema_version": 3, "q": "harbours"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{inflected}");
        assert!(
            component_match_entry_ids(&inflected).contains(&word_entry_id),
            "屈折词形应命中原形词条：{inflected}"
        );

        for (kind, expected, unexpected) in [
            ("word", &word_entry_id, &phrase_entry_id),
            ("phrase", &phrase_entry_id, &word_entry_id),
        ] {
            let (status, filtered) = search_component_targets(
                &state,
                &bearer,
                json!({"schema_version": 3, "q": "harbour", "kind": kind}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{filtered}");
            let ids = component_match_entry_ids(&filtered);
            assert!(ids.contains(expected), "kind={kind} 应保留：{filtered}");
            assert!(
                !ids.contains(unexpected),
                "kind={kind} 应过滤掉：{filtered}"
            );
        }

        // 通配符字面量：% 被转义，只会命中真的带百分号的词面，也就是没有。
        let (status, wildcard) =
            search_component_targets(&state, &bearer, json!({"schema_version": 3, "q": "%"})).await;
        assert_eq!(status, StatusCode::OK, "{wildcard}");
        assert_eq!(
            wildcard["matches"],
            json!([]),
            "% 不得当通配符用：{wildcard}"
        );
        assert_eq!(wildcard["total"], 0);
        assert_eq!(wildcard["truncated"], false);

        let (status, paged) = search_component_targets(
            &state,
            &bearer,
            json!({"schema_version": 3, "q": "harbour", "page_size": 1}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{paged}");
        assert_eq!(paged["matches"].as_array().unwrap().len(), 1);
        assert_eq!(paged["truncated"], true, "超出 page_size 必须标 truncated");
        assert!(paged["total"].as_u64().unwrap() > 1, "{paged}");

        for body in [
            json!({"schema_version": 3, "q": " harbour"}),
            json!({"schema_version": 3, "q": "harbour "}),
            json!({"schema_version": 3, "q": ""}),
            json!({"schema_version": 3, "q": "h".repeat(101)}),
        ] {
            let (status, rejected) = search_component_targets(&state, &bearer, body.clone()).await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{body} 应被拒：{rejected}"
            );
            assert_eq!(rejected["code"], "validation_failed", "{rejected}");
            assert_eq!(rejected["meta"]["code"], "q", "{rejected}");
        }
        for body in [
            json!({"schema_version": 3, "q": "harbour", "page_size": 0}),
            json!({"schema_version": 3, "q": "harbour", "page_size": 201}),
        ] {
            let (status, rejected) = search_component_targets(&state, &bearer, body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body} 应被拒：{rejected}");
            assert_eq!(rejected["code"], "invalid_query", "{rejected}");
            assert_eq!(rejected["field"], "page_size", "{rejected}");
        }
    })
    .await;
    assert_single_router(
        "component_target_search_matches_published_surfaces_and_hides_drafts_and_archived",
        router_stats,
    );
}

#[sqlx::test]
async fn component_target_search_keeps_its_gate_and_discovery_route_is_removed(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis).with_smart_lexicon_v3_flags_for_test(
        SmartLexiconV3Flags {
            sentence_target_discovery: false,
            ..SmartLexiconV3Flags::all_enabled()
        },
    );
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let (status, gated) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{gated}");
    assert_eq!(gated["code"], "smart_lexicon_v3_storage_unavailable");

    let (status, resolve_gated) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/sentence-targets/resolve"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "sentence_text": "harbour",
            "source_dialect": "common",
            "mode": "all_published_targets"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resolve_gated}");
}

#[sqlx::test]
async fn component_target_search_deduplicates_more_than_2000_surfaces_without_truncation(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    let (published, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "harbour club", json!([])).await;
    let entry_id = Uuid::parse_str(published["word"]["id"].as_str().unwrap()).unwrap();

    // 重复投影不能消耗可遍历窗口；超过旧2000行上限仍应返回完整去重候选。
    let cloned = sqlx::query(
        r#"
        INSERT INTO lexicon.surface_sources (
            entry_id, source_id, source_kind, source_node_id, language, entry_kind, dialect,
            dialect_scope, surface, normalized_surface, normalization_version, source_revision,
            is_deleted, content_scope, publication_id, pos_id, pos, form_type,
            content_schema_version, form_id, variant_id, group_ids, projection_version
        )
        SELECT base.entry_id, base.source_id || ':bulk:' || bulk.n, base.source_kind,
               base.source_node_id, base.language, base.entry_kind, base.dialect,
               base.dialect_scope, base.surface, base.normalized_surface,
               base.normalization_version, base.source_revision, base.is_deleted,
               base.content_scope, base.publication_id, base.pos_id, base.pos, base.form_type,
               base.content_schema_version, base.form_id, base.variant_id, base.group_ids,
               base.projection_version
        FROM (
            SELECT * FROM lexicon.surface_sources
            WHERE entry_id = $1
              AND content_scope = 'current_publication'
              AND is_deleted = FALSE
              AND pos_id IS NOT NULL
              AND surface ILIKE '%harbour%'
            ORDER BY source_id
            LIMIT 1
        ) base, generate_series(1, 2000) AS bulk(n)
        "#,
    )
    .bind(entry_id)
    .execute(&pool)
    .await
    .expect("应能把词面行复制到扫描上限");
    assert_eq!(cloned.rows_affected(), 2000);

    let (status, capped) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "page_size": 200}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{capped}");
    assert_eq!(
        capped["truncated"], false,
        "重复词面去重后完整返回，不得产生假截断：{capped}"
    );
    let matches = capped["matches"].as_array().unwrap();
    assert!(matches.len() < 200, "重复词面不得产生重复候选：{capped}");
    assert!(
        matches
            .iter()
            .any(|candidate| candidate["entry_id"] == json!(entry_id)),
        "触顶不该把命中的词条整个丢掉：{capped}"
    );
}

#[sqlx::test]
async fn component_target_search_ranks_exact_before_prefix_before_contains_and_pages_with_a_cursor(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);

    // 字典序是 big harbour < harbour < harbour club，档位却是 harbour（等于）< harbour club
    // （前缀）< big harbour（包含）。只按字典序排的话，点 harbour 先看到的是 big harbour。
    let word_draft =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let (status, word_published) = publish_reviewed_v3(&state, &bearer, &word_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{word_published}");
    let exact_id = word_published["word"]["id"].as_str().unwrap().to_owned();
    let (prefix_published, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "harbour club", json!([])).await;
    let prefix_id = prefix_published["word"]["id"].as_str().unwrap().to_owned();
    let (contains_published, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "big harbour", json!([])).await;
    let contains_id = contains_published["word"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let entry_sequence = |response: &Value| -> Vec<String> {
        response["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|candidate| candidate["entry_id"].as_str().unwrap().to_owned())
            .collect()
    };
    let distinct_in_order = |sequence: &[String]| -> Vec<String> {
        let mut seen = HashSet::new();
        sequence
            .iter()
            .filter(|id| seen.insert((*id).clone()))
            .cloned()
            .collect()
    };

    let (status, whole) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "page_size": 200}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{whole}");
    let whole_sequence = entry_sequence(&whole);
    assert_eq!(
        distinct_in_order(&whole_sequence),
        vec![exact_id.clone(), prefix_id.clone(), contains_id.clone()],
        "等于 → 前缀 → 包含，而不是字典序：{whole}"
    );
    assert!(
        whole.get("next_cursor").is_none(),
        "一页装得下就不该有下一页：{whole}"
    );
    assert_eq!(whole["truncated"], false);
    assert!(
        whole_sequence.len() > 3,
        "三个词条各自展开多条候选，才能让逐条翻页有意义：{whole}"
    );

    // 逐条翻页：每页 1 条，拼起来必须与整页的顺序逐条相同，total 全程不变。
    let mut cursor: Option<String> = None;
    let mut walked = Vec::new();
    for _ in 0..200 {
        let mut body = json!({"schema_version": 3, "q": "harbour", "page_size": 1});
        if let Some(cursor) = &cursor {
            body["cursor"] = json!(cursor);
        }
        let (status, page) = search_component_targets(&state, &bearer, body).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["total"], whole["total"], "{page}");
        let mut ids = entry_sequence(&page);
        assert_eq!(ids.len(), 1, "{page}");
        walked.append(&mut ids);
        match page["next_cursor"].as_str() {
            Some(next) => {
                assert_eq!(page["truncated"], true, "有下一页必须标 truncated：{page}");
                cursor = Some(next.to_owned());
            }
            None => {
                assert_eq!(page["truncated"], false, "最后一页不该标 truncated：{page}");
                break;
            }
        }
    }
    assert_eq!(walked, whole_sequence, "翻页拼接必须与整页逐条一致");

    // 游标绑定 q 与 kind，但无关词库更新不使稳定节点游标失效。
    let (status, first) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "page_size": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    for body in [
        json!({"schema_version": 3, "q": "harbour club", "page_size": 1, "cursor": cursor}),
        json!({"schema_version": 3, "q": "harbour", "kind": "phrase", "page_size": 1, "cursor": cursor}),
        json!({"schema_version": 3, "q": "harbour", "page_size": 1, "cursor": "garbage"}),
    ] {
        let (status, rejected) = search_component_targets(&state, &bearer, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} 应被拒：{rejected}");
        assert_eq!(rejected["code"], "invalid_query", "{rejected}");
        assert_eq!(rejected["field"], "cursor", "{rejected}");
    }
    sqlx::query(
        "UPDATE lexicon.sentence_discovery_generation SET generation = generation + 1 WHERE singleton = TRUE",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, continued) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "page_size": 1, "cursor": cursor}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{continued}");
    assert_eq!(continued["matches"][0], whole["matches"][1]);

    // 已返回词条归档不能导致 offset 跳过后续候选，新插入的排序靠后词条仍可见。
    sqlx::query("UPDATE lexicon.entries SET archived_at = now() WHERE id = $1")
        .bind(Uuid::parse_str(&exact_id).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let (inserted, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "harbour port", json!([])).await;
    let (status, remaining) = search_component_targets(
        &state,
        &bearer,
        json!({"schema_version": 3, "q": "harbour", "page_size": 200, "cursor": cursor}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{remaining}");
    assert_eq!(
        distinct_in_order(&entry_sequence(&remaining)),
        vec![
            prefix_id,
            inserted["word"]["id"].as_str().unwrap().to_owned(),
            contains_id
        ]
    );
    assert_eq!(remaining["truncated"], false);
    assert!(remaining.get("next_cursor").is_none());
    }).await;
    assert_single_router(
        "component_target_search_ranks_exact_before_prefix_before_contains_and_pages_with_a_cursor",
        router_stats,
    );
}

#[sqlx::test]
async fn v3_phrase_detection_drops_dictionary_word_pos_and_creates(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_term(&pool, "make up", "phrase", "common_unmarked").await;
    sqlx::query(
        "UPDATE dictionary.terms SET pos = ARRAY['verb'] WHERE normalized_term = 'make up'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(
            json!({"schema_version": 3, "language": "en", "kind": "phrase", "surface": "make up"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, created) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({"schema_version": 3, "kind": "phrase", "detection_id": detection["detection_id"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(detection["suggested_pos"], json!([]));
    assert_eq!(detection["builtin_dictionary"]["suggested_pos"], json!([]));
    assert_eq!(
        detection["builtin_dictionary"]["suggested_forms"],
        json!([])
    );
    assert_eq!(created["word"]["forms"]["pos"], json!([]));
    seed_phrase_noun(&pool).await;
    let (status, saved) = save_v3_forms_draft(
        &state,
        &bearer,
        created["word"]["id"].as_str().unwrap(),
        created["word"]["revision"].as_i64().unwrap(),
        phrase_forms_fixture("make up"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["word"]["forms"]["pos"][0]["pos"], PHRASE_NOUN);
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"],
        "make up"
    );
    let (status, repeated) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(
            json!({"schema_version": 3, "language": "en", "kind": "phrase", "surface": "make up"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repeated}");
    assert_eq!(repeated["suggested_pos"], json!([PHRASE_NOUN]));
}

#[sqlx::test]
async fn v3_phrase_detection_drops_existing_word_pos_but_keeps_matches(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_word(&pool, "over").await;
    create_v3_skeleton(&state, &bearer, "word", "over").await;
    // Remove dictionary evidence so this exercises only the existing-entry source.
    sqlx::query("DELETE FROM dictionary.terms WHERE normalized_term = 'over'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version": 3, "language": "en", "kind": "phrase", "surface": "over"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert!(
        !detection["matches"].as_array().unwrap().is_empty(),
        "{detection}"
    );
    assert_eq!(detection["suggested_pos"], json!([]), "{detection}");
}

#[sqlx::test]
async fn v3_detection_drops_suggested_pos_missing_from_catalog(pool: PgPool) {
    // 2026-09-06 起目录只种五个基础词性；内置词典映射出的介词等编码不在目录里时，
    // V3 检测必须像 V2 一样只建议目录现存的词性，否则前端会拿到无法保存的 pos。
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    seed_dictionary_word(&pool, "before").await;
    sqlx::query(
        "UPDATE dictionary.terms SET pos = ARRAY['preposition', 'verb', 'noun'] WHERE normalized_term = 'before'",
    )
    .execute(&pool)
    .await
    .expect("应能把内置词典词性改成含已下线编码");

    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": "word",
            "surface": "before"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    // 介词被过滤掉；其余保持词典给出的顺序（verb 在 noun 前），不按目录排序重排。
    assert_eq!(
        detection["suggested_pos"],
        json!(["verb", "noun"]),
        "目录里不存在的介词不得进入建议，且保持词典顺序"
    );
    assert_eq!(
        detection["builtin_dictionary"]["suggested_pos"],
        json!(["verb", "noun"])
    );
}

#[sqlx::test]
async fn v3_derivative_multiple_senses_publish_and_remove_independently(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let target = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let mut target_content =
        complete_v3_meanings_fixture(target["word"]["forms"]["pos"][0]["pos_id"].clone());
    let mut second = target_content["pos"][0]["senses"][0].clone();
    second["id"] = json!(Uuid::now_v7());
    second["definitions"][0]["id"] = json!(Uuid::now_v7());
    second["definitions"][0]["content_id"] = json!(Uuid::now_v7());
    second["definitions"][0]["content"] = rich_text("第二个派生词义");
    target_content["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(second);
    let target = save_v3_meanings(&state, &bearer, &target, target_content).await;
    let (status, target) = publish_reviewed_v3(&state, &bearer, &target).await;
    assert_eq!(status, StatusCode::CREATED, "{target}");
    let source = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let mut source_content =
        complete_v3_meanings_fixture(source["word"]["forms"]["pos"][0]["pos_id"].clone());
    let relations: Vec<Value> = target["word"]["meanings"]["pos"][0]["senses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sense| {
            json!({
                "id": Uuid::now_v7(), "relation": "derivative", "score": "80.00",
                "target_word_id": target["word"]["id"], "target_sense_id": sense["id"]
            })
        })
        .collect();
    assert_eq!(relations.len(), 2);
    source_content["pos"][0]["senses"][0]["relations"] = json!(relations);
    let saved = save_v3_meanings(&state, &bearer, &source, source_content).await;
    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let entry_id = Uuid::parse_str(source["word"]["id"].as_str().unwrap()).unwrap();
    let (status, reloaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stored = &reloaded["word"]["meanings"]["pos"][0]["senses"][0]["relations"];
    assert_eq!(stored.as_array().unwrap().len(), 2);
    for (index, expected) in relations.iter().enumerate() {
        assert_eq!(stored[index]["id"], expected["id"]);
        assert_eq!(
            stored[index]["target_sense_id"],
            expected["target_sense_id"]
        );
    }
    assert_ne!(stored[0]["target_gloss"], stored[1]["target_gloss"]);
    let refs: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publication_sense_refs WHERE publication_id = (SELECT current_publication_id FROM lexicon.entries WHERE id = $1) AND source_node_id = ANY($2)")
        .bind(entry_id).bind(relations.iter().map(|item| Uuid::parse_str(item["id"].as_str().unwrap()).unwrap()).collect::<Vec<_>>())
        .fetch_one(&pool).await.unwrap();
    assert_eq!(refs, 2);
    let mut content = writable_v3_meanings(&reloaded);
    content["pos"][0]["senses"][0]["relations"] = json!([relations[1]]);
    let saved = save_v3_meanings(&state, &bearer, &reloaded, content).await;
    let (status, republished) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{republished}");
    let remaining = &republished["word"]["meanings"]["pos"][0]["senses"][0]["relations"];
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert_eq!(remaining[0]["id"], relations[1]["id"]);
    assert_eq!(
        remaining[0]["target_sense_id"],
        relations[1]["target_sense_id"]
    );
    let refs: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publication_sense_refs WHERE publication_id = (SELECT current_publication_id FROM lexicon.entries WHERE id = $1) AND source_node_id = ANY($2)")
        .bind(entry_id).bind(relations.iter().map(|item| Uuid::parse_str(item["id"].as_str().unwrap()).unwrap()).collect::<Vec<_>>())
        .fetch_one(&pool).await.unwrap();
    assert_eq!(refs, 1);
}

/// 按 code 取形状问题的 field，不靠 field_issues 的位置——夹具以后多出别的问题时，
/// 位置依赖会以「field 不相等」误报，而不是指出夹具变了。
fn shape_issue_field(body: &Value) -> Option<&str> {
    body["field_issues"].as_array()?.iter().find_map(|issue| {
        (issue["code"] == "relation_target_shape_invalid").then(|| issue["field"].as_str())?
    })
}

/// 半绑定关系必须在保存时就被拒，不能留到前端重开词条时炸开。
///
/// `bound_target()` 是 zip，给了词条没给词义时它返回 None，这种形状因此曾被当成
/// 「未绑定」放行；而前端解析这个形状会直接抛错，表现是编辑器白屏而非一条校验提示。
#[sqlx::test]
async fn v3_relations_reject_half_bound_target_shapes(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let source = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let source_id = source["word"]["id"].as_str().unwrap();
    let target_id = target["word"]["id"].as_str().unwrap().to_owned();
    let base_revision = source["word"]["revision"].as_i64().unwrap();
    let content = complete_v3_meanings_fixture(source["word"]["forms"]["pos"][0]["pos_id"].clone());

    // 有词条没词义。
    let mut only_word = content.clone();
    only_word["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(), "relation": "derivative", "score": "80.00",
        "target_word_id": target_id
    }]);
    let only_word_for_save = only_word.clone();
    let (status, rejected) =
        save_v3_meanings_raw(&state, &bearer, source_id, base_revision, only_word).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(
        has_issue(&rejected, "relation_target_shape_invalid"),
        "给了词条没给词义应被拒：{rejected}"
    );
    assert_eq!(
        shape_issue_field(&rejected),
        Some("target_sense_id"),
        "缺的是词义，field 要指向它：{rejected}"
    );

    // 点「保存草稿」走的是 save 意图，而 semantic_issues 只在 complete 时回出，
    // 这条路径此前一路写到库层、撞 CHECK、兜底成 500。它才是用户实际会走的那条。
    let (status, rejected_on_save) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{source_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "intent": "save",
            "content": only_word_for_save
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "保存草稿也要拒掉半绑定，不能兜底成 500：{rejected_on_save}"
    );
    assert!(
        has_issue(&rejected_on_save, "relation_target_shape_invalid"),
        "{rejected_on_save}"
    );

    // 有词义没词条。
    let mut only_sense = content;
    only_sense["pos"][0]["senses"][0]["relations"] = json!([{
        "id": Uuid::now_v7(), "relation": "derivative", "score": "80.00",
        "target_sense_id": Uuid::now_v7()
    }]);
    let (status, rejected) =
        save_v3_meanings_raw(&state, &bearer, source_id, base_revision, only_sense).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert!(
        has_issue(&rejected, "relation_target_shape_invalid"),
        "给了词义没给词条应被拒：{rejected}"
    );
    assert_eq!(
        shape_issue_field(&rejected),
        Some("target_word_id"),
        "缺的是词条，field 要指向它：{rejected}"
    );
}

#[sqlx::test]
async fn v3_relations_require_explicit_sense_binding_and_keep_same_name_text(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let target = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let source = create_v3_with_annotated_complete_forms(&state, &pool, &bearer).await;
    let source_id = source["word"]["id"].as_str().unwrap();
    let target_id = target["word"]["id"].as_str().unwrap();
    let relation_id = Uuid::now_v7();
    let mut content =
        complete_v3_meanings_fixture(source["word"]["forms"]["pos"][0]["pos_id"].clone());
    content["pos"][0]["senses"][0]["relations"] = json!([{
        "id": relation_id, "relation": "synonym", "score": "80.00",
        "prebound_target_word_id": target_id
    }]);
    let (status, rejected) = save_v3_meanings_raw(
        &state,
        &bearer,
        source_id,
        source["word"]["revision"].as_i64().unwrap(),
        content.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    content["pos"][0]["senses"][0]["relations"] = json!([{
        "id": relation_id, "relation": "synonym", "score": "80.00",
        "pending_target_headword": "harbour"
    }]);
    let source = save_v3_meanings(&state, &bearer, &source, content.clone()).await;
    let source_revision = source["word"]["revision"].clone();
    let mut target_content =
        complete_v3_meanings_fixture(target["word"]["forms"]["pos"][0]["pos_id"].clone());
    let target_sense_id = target_content["pos"][0]["senses"][0]["id"].clone();
    let mut unreferenced_sense = target_content["pos"][0]["senses"][0].clone();
    unreferenced_sense["id"] = json!(Uuid::now_v7());
    unreferenced_sense["definitions"][0]["id"] = json!(Uuid::now_v7());
    unreferenced_sense["definitions"][0]["content_id"] = json!(Uuid::now_v7());
    target_content["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .insert(0, unreferenced_sense);
    let target = save_v3_meanings(&state, &bearer, &target, target_content).await;
    let (status, unchanged) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{source_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unchanged["word"]["revision"], source_revision);
    let source = save_v3_meanings(&state, &bearer, &source, content.clone()).await;
    assert!(
        source["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0]["target_word_id"]
            .is_null()
    );
    let (status, search) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/related-search?q=harbour&kind=word"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{search}");
    assert_eq!(search["results"], json!([]), "草稿不得进入候选：{search}");
    content["pos"][0]["senses"][0]["relations"] = json!([{
        "id": relation_id, "relation": "synonym", "score": "80.00",
        "target_word_id": target_id, "target_sense_id": target_sense_id
    }]);
    let source = save_v3_meanings(&state, &bearer, &source, content).await;
    assert_eq!(
        source["word"]["meanings"]["pos"][0]["senses"][0]["relations"][0]["target_word_id"],
        target_id
    );
    // 删除草稿词义后仍保留引用，影响读取精确定位来源，不能偷偷删除来源关系。
    let mut removed = writable_v3_meanings(&target);
    removed["pos"][0]["senses"] = json!([]);
    let (status, rejected) = call(&state, Method::PUT, &format!("{ROOT}/entries/{target_id}/steps/meanings"),
        &bearer, None, Some(json!({"schema_version": 3, "base_revision": target["word"]["revision"], "intent": "save", "content": removed}))).await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    let impact = inbound_references_of(&state, &bearer, target_id).await;
    let references = impact["items"].as_array().unwrap();
    assert_eq!(references.len(), 1, "{impact}");
    let reference = &references[0];
    assert_eq!(reference["kind"], "draft_relation");
    assert_eq!(reference["stale"], true);
    assert_eq!(
        reference["id"],
        json!(format!("draft_relation:{relation_id}"))
    );
    assert_eq!(reference["target"]["sense_id"], target_sense_id);
    assert_eq!(reference["source"]["entry_id"], json!(source_id));
    assert_eq!(reference["source"]["relation_type"], "synonym");
    assert_eq!(reference["source"]["node_id"], json!(relation_id));
    assert_eq!(
        reference["source"]["sense_id"],
        source["word"]["meanings"]["pos"][0]["senses"][0]["id"]
    );
    assert_eq!(reference["source"]["sense_gloss"], "港口");
    assert_eq!(reference["source"]["entry_kind"], "word");
    assert_eq!(reference["source"]["entry_status"], "draft");
    assert_eq!(
        reference["source"]["entry_headword"],
        source["word"]["presentation"]["label"]
    );
}

/// 草稿保存只拦本次改动破坏的引用。来源归档期间目标删掉被关联的词义、来源随后恢复，这条关联
/// 在目标已保存内容里本来就失效了：读接口照常标出失效，但目标之后的草稿保存不能被它挡住，
/// 否则编辑者自己解不开。
#[sqlx::test]
async fn v3_draft_saves_ignore_references_already_stale_in_saved_content(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let target = save_v3_meanings(
        &state,
        &bearer,
        &target,
        complete_v3_meanings_fixture(target["word"]["forms"]["pos"][0]["pos_id"].clone()),
    )
    .await;
    let target_id = target["word"]["id"].as_str().unwrap().to_owned();
    let target_uuid = Uuid::parse_str(&target_id).unwrap();
    let target_sense_id = target["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    let relation_id = Uuid::now_v7();
    let source = create_v3_word_with_relation(
        &state,
        &bearer,
        "wharf",
        json!({
            "id": relation_id, "relation": "synonym", "score": "80.00",
            "target_word_id": target_id, "target_sense_id": target_sense_id
        }),
    )
    .await;
    let source_uuid = Uuid::parse_str(source["word"]["id"].as_str().unwrap()).unwrap();

    // 来源归档期间，目标删掉被关联的词义不受这条关联约束（草稿保存，不走完整性校验）。
    archive_v3_entry(&state, &bearer, &source).await;
    let meanings_path = format!("{ROOT}/entries/{target_id}/steps/meanings");
    let mut removed = writable_v3_meanings(&target);
    removed["pos"][0]["senses"] = json!([]);
    let (status, pruned) = call(
        &state,
        Method::PUT,
        &meanings_path,
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": target["word"]["revision"],
            "intent": "save",
            "content": removed.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pruned}");

    // 恢复来源：关联重新算入站引用，但它指向的词义在目标已保存内容里早就没有了。
    let (source_revision, source_lifecycle_revision): (i64, i64) =
        sqlx::query_as("SELECT revision, lifecycle_revision FROM lexicon.entries WHERE id = $1")
            .bind(source_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    let (status, restored) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{source_uuid}/restore"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({"restore_as":"draft",
            "base_revision": source_revision,
            "base_lifecycle_revision": source_lifecycle_revision
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    let references = inbound_references_of(&state, &bearer, &target_id).await;
    let items = references["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{references}");
    assert_eq!(
        items[0]["id"],
        json!(format!("draft_relation:{relation_id}"))
    );
    assert_eq!(items[0]["stale"], true, "{references}");

    // 目标再保存（草稿）：这条失效引用不是本次改动破坏的，放行。
    let base_revision = pruned["word"]["revision"].as_i64().unwrap();
    let (status, resaved) = call(
        &state,
        Method::PUT,
        &meanings_path,
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "intent": "save",
            "content": removed
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "已失效的旧引用不该挡草稿保存：{resaved}"
    );
    assert_eq!(entry_revision(&pool, target_uuid).await, base_revision + 1);
}

/// Q5：别人草稿的关联词指向本词条词义时，删掉那个词性（词义随之消失）的词形保存被拦下；
/// 来源撤掉关联后同一份词形放行。
#[sqlx::test]
async fn v3_forms_save_retires_referenced_pos_and_preserves_source_for_repair(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let target = save_v3_meanings(
        &state,
        &bearer,
        &target,
        complete_v3_meanings_fixture(target["word"]["forms"]["pos"][0]["pos_id"].clone()),
    )
    .await;
    let target_id = target["word"]["id"].as_str().unwrap().to_owned();
    let target_uuid = Uuid::parse_str(&target_id).unwrap();
    let target_sense_id = target["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    let base_revision = target["word"]["revision"].as_i64().unwrap();
    let relation_id = Uuid::now_v7();
    let source = create_v3_word_with_relation(
        &state,
        &bearer,
        "wharf",
        json!({
            "id": relation_id, "relation": "synonym", "score": "80.00",
            "target_word_id": target_id, "target_sense_id": target_sense_id
        }),
    )
    .await;

    // 删掉唯一的词性：词义随之消失，关联词失去目标。
    let cleared = json!({"pos": []});
    let impact =
        preview_v3_forms_impact(&state, &bearer, &target_id, base_revision, &cleared).await;
    let blocked = impact["blocked_references"]
        .as_array()
        .unwrap_or_else(|| panic!("预览应列出被破坏的关联：{impact}"));
    assert_eq!(blocked.len(), 1, "{impact}");
    assert_eq!(blocked[0]["kind"], "draft_relation");
    assert_eq!(blocked[0]["stale"], true);
    assert_eq!(blocked[0]["target"]["sense_id"], target_sense_id);
    assert_eq!(blocked[0]["source"]["entry_id"], source["word"]["id"]);
    assert_eq!(blocked[0]["source"]["node_id"], json!(relation_id));
    assert_eq!(blocked[0]["source"]["relation_type"], "synonym");
    let (status, problem) = save_v3_forms_raw(
        &state,
        &bearer,
        &target_id,
        forms_input_after_impact(&impact, base_revision, "save", cleared.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{problem}");
    let after = inbound_references_of(&state, &bearer, &target_id).await;
    assert_eq!(after["items"], json!(blocked));
    assert_eq!(entry_revision(&pool, target_uuid).await, base_revision + 1);
    let retired: bool = sqlx::query_scalar(
        "SELECT removed_from_draft_at IS NOT NULL FROM lexicon.nodes WHERE entry_id = $1 AND id = $2",
    )
    .bind(target_uuid)
    .bind(Uuid::parse_str(target_sense_id.as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(retired, "草稿节点应保留墓碑，不物理删除");
    let base_revision = base_revision + 1;

    // 来源草稿撤掉关联后，影响列表随之清空。
    let mut unlinked = writable_v3_meanings(&source);
    unlinked["pos"][0]["senses"][0]["relations"] = json!([]);
    save_v3_meanings(&state, &bearer, &source, unlinked).await;
    let impact =
        preview_v3_forms_impact(&state, &bearer, &target_id, base_revision, &cleared).await;
    assert!(
        impact.get("blocked_references").is_none(),
        "关联撤掉后不再有入站引用：{impact}"
    );
    let (status, cleared_saved) = save_v3_forms_raw(
        &state,
        &bearer,
        &target_id,
        forms_input_after_impact(&impact, base_revision, "save", cleared),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared_saved}");
    assert_eq!(cleared_saved["word"]["forms"]["pos"], json!([]));
    assert_eq!(cleared_saved["word"]["meanings"]["pos"], json!([]));
}

// Annotation tests use unique SQLx test names so they cannot reuse another task's databases.
async fn entry_annotations_create_body(
    state: &AppState,
    bearer: &str,
    surface: &str,
    headwords: Value,
) -> Value {
    let (status, detection) = call(
        state,
        Method::POST,
        &format!("{ROOT}/detections"),
        bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":surface})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word","headwords":headwords})
}

async fn entry_annotations_submit(
    state: &AppState,
    bearer: &str,
    key: Uuid,
    body: &mut Value,
) -> (StatusCode, Value) {
    for _ in 0..3 {
        let (status, response) = historical_word(state, bearer, key, body.clone()).await;
        if matches!(
            response["code"].as_str(),
            Some("surface_match_acknowledgement_required" | "surface_matches_changed")
        ) {
            let token = &response["meta"]["surface_match_page"]["surface_confirmation_token"];
            assert!(token.is_string(), "{response}");
            body["confirmed_surface_match_token"] = token.clone();
        } else {
            return (status, response);
        }
    }
    panic!("surface confirmation did not stabilize");
}

fn entry_annotations_updates(conflict: &Value, labels: &[&str]) -> Value {
    let entries = conflict["meta"]["annotation_conflict"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), labels.len(), "{conflict}");
    json!(entries.iter().zip(labels).map(|(entry, label)| json!({
        "entry_id":entry["entry_id"],"annotation":label,"base_annotation_revision":entry["annotation_revision"]
    })).collect::<Vec<_>>())
}

#[sqlx::test]
async fn entry_annotations_atomic_third_entry_edit_and_idempotency(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let first = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    assert_eq!(first["word"]["annotation"], Value::Null);
    assert_eq!(first["word"]["annotation_revision"], 1);
    let first_id = first["word"]["id"].as_str().unwrap();
    let mut body = entry_annotations_create_body(
        &state,
        &bearer,
        "harbour",
        json!({"mode":"unified","common":"harbour"}),
    )
    .await;
    let key = Uuid::now_v7();
    let (status, required) = entry_annotations_submit(&state, &bearer, key, &mut body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{required}");
    assert_eq!(required["code"], "annotation_conflict");
    assert_eq!(
        required["meta"]["annotation_conflict"]["reason"],
        "required"
    );
    // 自己创建的条目也要带 created_by，且指向自己——前端据此把这一行开放编辑。
    for entry in required["meta"]["annotation_conflict"]["entries"]
        .as_array()
        .unwrap()
    {
        assert_eq!(entry["created_by"], json!(admin_id), "{required}");
        assert_eq!(entry["created_by_name"], "词库测试管理员", "{required}");
    }
    body["annotation"] = json!(" Two ");
    body["annotation_updates"] = entry_annotations_updates(&required, &[" One "]);
    let (a, b) = tokio::join!(
        historical_word(&state, &bearer, key, body.clone()),
        historical_word(&state, &bearer, key, body.clone())
    );
    assert_eq!(a.0, StatusCode::CREATED, "{a:?}");
    assert_eq!(a, b, "concurrent identical commands must return one entry");
    let (_, second) = a;
    assert_eq!(second["word"]["annotation"], "Two");
    let (status, replay) = entry_annotations_submit(&state, &bearer, key, &mut body).await;
    assert_eq!(status, StatusCode::CREATED, "{replay}");
    assert_eq!(replay, second);
    let second_id = second["word"]["id"].as_str().unwrap();
    let (_, read_first) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{first_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(read_first["word"]["annotation"], "One");
    assert_eq!(read_first["word"]["annotation_revision"], 2);
    assert_eq!(read_first["word"]["revision"], first["word"]["revision"]);
    assert_eq!(
        read_first["word"]["has_unpublished_changes"],
        first["word"]["has_unpublished_changes"]
    );
    let mut changed_body = body.clone();
    changed_body["annotation"] = json!("changed");
    let (_, response) = entry_annotations_submit(&state, &bearer, key, &mut changed_body).await;
    assert_eq!(response["code"], "idempotency_conflict");

    let mut third_body = entry_annotations_create_body(
        &state,
        &bearer,
        "harbour",
        json!({"mode":"unified","common":"harbour"}),
    )
    .await;
    let third_key = Uuid::now_v7();
    let (_, third_required) =
        entry_annotations_submit(&state, &bearer, third_key, &mut third_body).await;
    third_body["annotation"] = json!("THREE");
    third_body["annotation_updates"] =
        entry_annotations_updates(&third_required, &["three", "updated"]);
    let (_, duplicate) =
        entry_annotations_submit(&state, &bearer, third_key, &mut third_body).await;
    assert_eq!(
        duplicate["meta"]["annotation_conflict"]["reason"],
        "duplicate"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let labels: Vec<Option<String>> =
        sqlx::query_scalar("SELECT annotation FROM lexicon.entries ORDER BY annotation")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(labels, vec![Some("One".to_owned()), Some("Two".to_owned())]);
    third_body["annotation_updates"] =
        entry_annotations_updates(&third_required, &["First", "Second"]);
    let mut stale = third_body.clone();
    stale["annotation_updates"][0]["base_annotation_revision"] = json!(999);
    let (_, response) = entry_annotations_submit(&state, &bearer, third_key, &mut stale).await;
    assert_eq!(
        response["meta"]["annotation_conflict"]["reason"],
        "revision_conflict"
    );
    // A late INSERT error occurs after old annotations have been updated; all writes must roll back.
    sqlx::query("ALTER TABLE lexicon.entries ADD CONSTRAINT entry_annotations_injected_failure CHECK (annotation IS DISTINCT FROM 'FAIL')").execute(&pool).await.unwrap();
    let mut failing = third_body.clone();
    failing["annotation"] = json!("FAIL");
    let (status, _) = entry_annotations_submit(&state, &bearer, third_key, &mut failing).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let labels: Vec<Option<String>> =
        sqlx::query_scalar("SELECT annotation FROM lexicon.entries ORDER BY annotation")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(labels, vec![Some("One".to_owned()), Some("Two".to_owned())]);
    sqlx::query("ALTER TABLE lexicon.entries DROP CONSTRAINT entry_annotations_injected_failure")
        .execute(&pool)
        .await
        .unwrap();
    let (status, third) =
        entry_annotations_submit(&state, &bearer, third_key, &mut third_body).await;
    assert_eq!(status, StatusCode::CREATED, "{third}");

    let edit_path = format!("{ROOT}/entries/{second_id}/annotation");
    let (_, second_now) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{second_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    let revision = second_now["word"]["annotation_revision"].clone();
    let (_, conflict) = call(
        &state,
        Method::PATCH,
        &edit_path,
        &bearer,
        None,
        Some(json!({"annotation":"three","base_annotation_revision":revision})),
    )
    .await;
    assert_eq!(
        conflict["meta"]["annotation_conflict"]["reason"],
        "duplicate"
    );
    let (status, saved) = call(
        &state,
        Method::PATCH,
        &edit_path,
        &bearer,
        None,
        Some(json!({"annotation":"😀".repeat(20),"base_annotation_revision":revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, stale) = call(
        &state,
        Method::PATCH,
        &edit_path,
        &bearer,
        None,
        Some(json!({"annotation":"new","base_annotation_revision":revision})),
    )
    .await;
    assert_eq!(
        stale["meta"]["annotation_conflict"]["reason"],
        "revision_conflict"
    );
    let (status, invalid) = call(&state, Method::PATCH, &edit_path, &bearer, None, Some(json!({"annotation":"😀".repeat(21),"base_annotation_revision":saved["annotation_revision"]}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    let (_, listed) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page_size=20"),
        &bearer,
        None,
        None,
    )
    .await;
    assert!(
        listed["words"]
            .as_array()
            .unwrap()
            .iter()
            .all(|word| word["annotation"].is_string() && word["annotation_revision"].is_number())
    );
}

// Used only by legacy scenarios that explicitly opt into homonym fixtures.
async fn create_annotated_fixture(
    state: &AppState,
    bearer: &str,
    key: Uuid,
    mut body: Value,
) -> (StatusCode, Value) {
    let (status, response) = historical_word(state, bearer, key, body.clone()).await;
    if response["code"] != "annotation_conflict" {
        return (status, response);
    }
    assert_eq!(
        response["meta"]["annotation_conflict"]["reason"], "required",
        "{response}"
    );

    body["annotation"] = json!(format!("new-{}", &key.simple().to_string()[20..]));
    body["annotation_updates"] = json!(response["meta"]["annotation_conflict"]["entries"].as_array().unwrap().iter().map(|entry| {
        let label = entry["annotation"].as_str().map(str::to_owned).unwrap_or_else(|| format!("old-{}", &entry["entry_id"].as_str().unwrap()[24..]));
        json!({"entry_id":entry["entry_id"],"annotation":label,"base_annotation_revision":entry["annotation_revision"]})
    }).collect::<Vec<_>>());
    historical_word(state, bearer, key, body).await
}

#[sqlx::test]
async fn entry_annotations_variant_only_and_distinct_create_edit_race(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let first = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let first_id = first["word"]["id"].as_str().unwrap();
    let mut forms = first["word"]["forms"].clone();
    forms["pos"][0]["forms"][1]["form_type"] = json!("plural");
    forms["pos"][0]["forms"][1]["regional_variants"]["uk"]["spelling"] = json!("harbours");
    forms["pos"][0]["forms"][1]["regional_variants"]["us"]["spelling"] = json!("harbors");
    save_v3_forms_after_impact(
        &state,
        &bearer,
        first_id,
        first["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    let mut variant = entry_annotations_create_body(
        &state,
        &bearer,
        "harbours",
        json!({"mode":"unified","common":"harbours"}),
    )
    .await;
    let (status, created) =
        entry_annotations_submit(&state, &bearer, Uuid::now_v7(), &mut variant).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "ordinary form warning must not require annotation: {created}"
    );
    assert_eq!(created["word"]["annotation"], Value::Null);
    let mut a = entry_annotations_create_body(
        &state,
        &bearer,
        "harbour",
        json!({"mode":"unified","common":"harbour"}),
    )
    .await;
    let mut b = entry_annotations_create_body(
        &state,
        &bearer,
        "harbour",
        json!({"mode":"unified","common":"harbour"}),
    )
    .await;
    let ka = Uuid::now_v7();
    let kb = Uuid::now_v7();
    let (_, ra) = entry_annotations_submit(&state, &bearer, ka, &mut a).await;
    let (_, rb) = entry_annotations_submit(&state, &bearer, kb, &mut b).await;
    a["annotation"] = json!("new-a");
    a["annotation_updates"] = entry_annotations_updates(&ra, &["old"]);
    b["annotation"] = json!("new-b");
    b["annotation_updates"] = entry_annotations_updates(&rb, &["old"]);
    let edit_path = format!("{ROOT}/entries/{first_id}/annotation");
    let (a, b, edit) = tokio::join!(
        historical_word(&state, &bearer, ka, a),
        historical_word(&state, &bearer, kb, b),
        call(
            &state,
            Method::PATCH,
            &edit_path,
            &bearer,
            None,
            Some(json!({"annotation":"edited","base_annotation_revision":1}))
        )
    );
    let results = [&a, &b, &edit];
    assert_eq!(
        results.iter().filter(|r| r.0.is_success()).count(),
        1,
        "{results:?}"
    );
    assert!(
        results
            .iter()
            .all(|r| r.0.is_success() || r.0 == StatusCode::CONFLICT),
        "{results:?}"
    );
    let (revision, count): (i64,i64) = sqlx::query_as("SELECT annotation_revision, (SELECT count(*) FROM lexicon.entries) FROM lexicon.entries WHERE id = $1")
        .bind(Uuid::parse_str(first_id).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(revision, 2);
    assert_eq!(
        count,
        2 + i64::from(a.0.is_success()) + i64::from(b.0.is_success())
    );
}

#[sqlx::test]
async fn retired_v3_create_rejects_a_confirmed_detection_without_mutating_history(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, tsz_rust::router(state))
            .await
            .unwrap()
    });
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://{address}{ROOT}/detections"))
        .bearer_auth(&bearer)
        .header("content-type", "application/json")
        .body(
            json!({"schema_version":3,"language":"en","kind":"word","surface":"harbour"})
                .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let detection: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    let body = json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word",
        "headwords":{"mode":"unified","common":"Harbour"},
        "confirmed_surface_match_token":detection["surface_match_page"]["surface_confirmation_token"]});
    assert!(
        body["confirmed_surface_match_token"].is_string(),
        "{detection}"
    );
    let key = Uuid::now_v7();
    let response = client
        .post(format!("http://{address}{ROOT}/entries"))
        .bearer_auth(&bearer)
        .header("content-type", "application/json")
        .header("Idempotency-Key", key.to_string())
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::GONE);
    let problem: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    assert_eq!(problem["code"], "capability_unavailable");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    server.abort();
}

#[sqlx::test]
async fn surface_confirm_bugfix_rejects_changed_evidence(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let first = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    for scenario in ["headwords", "mode", "annotation", "new_match", "policy"] {
        let (_, detection) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/detections"),
            &bearer,
            None,
            Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"harbour"})),
        )
        .await;
        let mut body = json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word",
            "headwords":{"mode":"unified","common":"Harbour"},
            "confirmed_surface_match_token":detection["surface_match_page"]["surface_confirmation_token"]});
        match scenario {
            "headwords" => {
                body["headwords"] =
                    json!({"mode":"distinguish","uk":"harbour","us":"harbor","source_dialect":"uk"})
            }
            "mode" => {
                body["headwords"] = json!({"mode":"distinguish","uk":"Harbour","us":"Harbour","source_dialect":"uk"})
            }
            "annotation" => {
                let (status, result) = call(
                    &state,
                    Method::PATCH,
                    &format!(
                        "{ROOT}/entries/{}/annotation",
                        first["word"]["id"].as_str().unwrap()
                    ),
                    &bearer,
                    None,
                    Some(json!({"annotation":"changed","base_annotation_revision":1})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{result}");
            }
            "new_match" => {
                let mut fresh = entry_annotations_create_body(
                    &state,
                    &bearer,
                    "harbour",
                    json!({"mode":"unified","common":"harbour"}),
                )
                .await;
                let key = Uuid::now_v7();
                let (_, conflict) =
                    entry_annotations_submit(&state, &bearer, key, &mut fresh).await;
                fresh["annotation"] = json!("new record");
                fresh["annotation_updates"] = entry_annotations_updates(&conflict, &["changed"]);
                let (status, result) =
                    entry_annotations_submit(&state, &bearer, key, &mut fresh).await;
                assert_eq!(status, StatusCode::CREATED, "{result}");
            }
            "policy" => {
                state
                    .surface_policy_store_for_test()
                    .transition(
                        &pool,
                        SurfacePolicyNameV2::SurfaceWarningAcknowledgement,
                        false,
                    )
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let (_, response) = historical_word(&state, &bearer, Uuid::now_v7(), body).await;
        assert_eq!(
            response["code"],
            if scenario == "policy" {
                "surface_policy_changed"
            } else {
                "surface_matches_changed"
            },
            "{scenario}: {response}"
        );
    }
}

#[sqlx::test]
async fn surface_confirm_bugfix_confirms_all_suggested_dictionary_forms(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let dataset_id: i64 =
        sqlx::query_scalar("SELECT id FROM dictionary.datasets WHERE status = 'active'")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.content_imports (
            dataset_id, input_sha256, source_locator, source_version,
            record_count, parser_version
        ) VALUES (
            $1, repeat('a', 64), 'https://kaikki.org/test-source',
            'enwiktionary-content-test', 1, 'forms-sounds-v1'
        )
        "#,
    )
    .bind(dataset_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO dictionary.entry_contents (
            dataset_id, source_key, normalized_term, pos, senses,
            forms, sounds, source_locator
        ) VALUES (
            $1, 'kaikki:harbour:noun:test', 'harbour', 'noun', '[]'::jsonb,
            $2, $3, 'https://kaikki.org/dictionary/English/meaning/c/ch/harbour.html'
        )
        "#,
    )
    .bind(dataset_id)
    .bind(json!([{"form": "harbor", "tags": ["plural"]}]))
    .bind(json!([{"ipa": "/harbour/"}]))
    .execute(&pool)
    .await
    .unwrap();

    let (_, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"harbour"})),
    )
    .await;
    let body = json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word",
        "headwords":{"mode":"unified","common":"harbour"},
        "confirmed_surface_match_token":detection["surface_match_page"]["surface_confirmation_token"]});
    assert!(
        body["confirmed_surface_match_token"].is_string(),
        "{detection}"
    );
    let (_, response) = historical_word(&state, &bearer, Uuid::now_v7(), body).await;
    assert_eq!(
        response["code"], "annotation_conflict",
        "default dictionary forms must be confirmed during detection: {response}"
    );
}

#[sqlx::test]
async fn detection_returns_existing_historical_draft_but_creation_stays_retired(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let existing = create_legacy_v3_empty_skeleton(&state, &bearer, "emptydraftprobe").await;
    let (status, detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"emptydraftprobe"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    assert_eq!(detection["existing_draft_id"], json!(existing));
    let input = json!({"schema_version":3,"detection_id":detection["detection_id"],"kind":"word",
        "headwords":{"mode":"unified","common":"emptydraftprobe"}});
    let (status, problem) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(input),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{problem}");
    assert_eq!(problem["code"], "capability_unavailable");
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM lexicon.entries")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(ids, [existing]);
}

#[sqlx::test]
async fn empty_draft_bugfix_visibility_race_archive_and_resume(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let other = token(&state, seed_admin(&pool).await);
    // A draft created after detection is informational and must not block creation.
    let (_, before) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"harbour"})),
    )
    .await;
    assert!(before.get("existing_draft_id").is_none());
    let id = create_legacy_v3_empty_skeleton(&state, &bearer, "harbour").await;
    let (status, raced) = create_annotated_fixture(&state, &bearer, Uuid::now_v7(),
        json!({"schema_version":3,"detection_id":before["detection_id"],"kind":"word","headwords":{"mode":"unified","common":"harbour"}})).await;
    assert_eq!(status, StatusCode::CREATED, "{raced}");
    assert_ne!(raced["word"]["id"], id.to_string());
    // Other administrators see the same non-blocking draft hint.
    let (_, visible) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &other,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"harbour"})),
    )
    .await;
    assert_eq!(visible["existing_draft_id"], id.to_string(), "{visible}");
    // 空骨架没有词形行，所以照旧没有 surface 命中可亮——报的是「已有人在建」而非命中。
    assert_eq!(visible["matches"], json!([]));
    let (status, created_by_other) = create_annotated_fixture(
        &state,
        &other,
        Uuid::now_v7(),
        json!({"schema_version":3,"detection_id":visible["detection_id"],"kind":"word"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created_by_other}");
    assert_ne!(created_by_other["word"]["id"], id.to_string());
    assert_ne!(created_by_other["word"]["id"], raced["word"]["id"]);
    // Same surface in another kind must not expose a word draft.
    let (_, phrase) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"phrase","surface":"harbour"})),
    )
    .await;
    assert!(phrase.get("existing_draft_id").is_none(), "{phrase}");
    let (status, original) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{original}");
    assert_eq!(original["word"]["id"], id.to_string());
    save_v3_forms_after_impact(
        &state,
        &bearer,
        &id.to_string(),
        1,
        "save",
        complete_v3_forms_fixture(),
    )
    .await;
    let (_, saved) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":"harbour"})),
    )
    .await;
    assert_eq!(saved["existing_draft_id"], raced["word"]["id"]);
    assert!(!saved["matches"].as_array().unwrap().is_empty());
    let (_, annotations) = historical_word(&state, &bearer, Uuid::now_v7(), json!({"schema_version":3,"detection_id":saved["detection_id"],"kind":"word",
            "headwords":{"mode":"unified","common":"harbour"},
            "confirmed_surface_match_token":saved["surface_match_page"]["surface_confirmation_token"]})).await;
    assert_eq!(annotations["code"], "annotation_conflict", "{annotations}");
    let archived_id = create_legacy_v3_empty_skeleton(&state, &bearer, "emptyarchiveprobe").await;
    let (_, before_archive) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(
            json!({"schema_version":3,"language":"en","kind":"word","surface":"emptyarchiveprobe"}),
        ),
    )
    .await;
    assert_eq!(before_archive["existing_draft_id"], archived_id.to_string());
    let (status, archived) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/archive-batch"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({"entries":[{"id":archived_id,"base_revision":1,"base_lifecycle_revision":1}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    let (_, absent) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(
            json!({"schema_version":3,"language":"en","kind":"word","surface":"emptyarchiveprobe"}),
        ),
    )
    .await;
    assert!(absent.get("existing_draft_id").is_none(), "{absent}");
    let (status, replacement) = historical_word(
        &state,
        &bearer,
        Uuid::now_v7(),
        json!({"schema_version":3,"detection_id":before_archive["detection_id"],"kind":"word"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "stale hint must not block after archive: {replacement}"
    );
    assert_ne!(replacement["word"]["id"], archived_id.to_string());
    // Final confirmed keys, not the obsolete original detection surface, own the skeleton.
    let final_body = entry_annotations_create_body(
        &state,
        &bearer,
        "emptyoldprobe",
        json!({"mode":"unified","common":"emptyfinalprobe"}),
    )
    .await;
    let (status, final_draft) = historical_word(&state, &bearer, Uuid::now_v7(), final_body).await;
    assert_eq!(status, StatusCode::CREATED, "{final_draft}");
    for surface in ["emptyoldprobe", "emptyfinalprobe"] {
        let (_, detection) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/detections"),
            &bearer,
            None,
            Some(json!({"schema_version":3,"language":"en","kind":"word","surface":surface})),
        )
        .await;
        if surface == "emptyoldprobe" {
            assert!(detection.get("existing_draft_id").is_none(), "{detection}");
        } else {
            assert_eq!(detection["existing_draft_id"], final_draft["word"]["id"]);
        }
    }
}

/// 标注遵守词条编辑动作与归属范围，范围扩展不等于超管身份。
#[sqlx::test]
async fn entry_annotation_edit_requires_action_and_ownership_scope(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner = token(&state, seed_admin_with_role(&pool, AdminRole::Admin).await);
    let outsider_id = seed_admin_with_role(&pool, AdminRole::Admin).await;
    let outsider = token(&state, outsider_id);
    let super_admin = token(
        &state,
        seed_admin_with_role(&pool, AdminRole::SuperAdmin).await,
    );
    let entry = create_v3_with_complete_forms(&state, &pool, &owner).await;
    let path = format!(
        "{ROOT}/entries/{}/annotation",
        entry["word"]["id"].as_str().unwrap()
    );

    let (status, denied) = call(
        &state,
        Method::PATCH,
        &path,
        &outsider,
        None,
        Some(json!({"annotation":"nope","base_annotation_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["code"], "entry_annotation_forbidden", "{denied}");

    // 具有编辑动作的普通创建者可以编辑自己的标注。
    let (status, saved) = call(
        &state,
        Method::PATCH,
        &path,
        &owner,
        None,
        Some(json!({"annotation":"1","base_annotation_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'words.edit_others',$1)")
        .bind(outsider_id).execute(&pool).await.unwrap();
    let (status, scoped) = call(
        &state,
        Method::PATCH,
        &path,
        &outsider,
        None,
        Some(
            json!({"annotation":"scoped","base_annotation_revision":saved["annotation_revision"]}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scoped}");
    let role: String = sqlx::query_scalar("SELECT role FROM admins WHERE id=$1")
        .bind(outsider_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(role, "admin");

    let (status, overridden) = call(
        &state,
        Method::PATCH,
        &path,
        &super_admin,
        None,
        Some(json!({"annotation":"2","base_annotation_revision":scoped["annotation_revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "超管可以改任何词条：{overridden}");
    assert_eq!(overridden["annotation"], "2");
}

/// 超管不豁免「填满整组」：它的可写集合就是整组，所以建条撞名时每个组员都要给值。
///
/// 普通管理员只能改自己的标注；超管还必须补齐其他创建者的空标注草稿。
#[sqlx::test]
async fn entry_annotations_super_admin_must_fill_whole_group(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner_id = seed_admin(&pool).await;
    let owner = token(&state, owner_id);
    let super_admin = token(
        &state,
        seed_admin_with_role(&pool, AdminRole::SuperAdmin).await,
    );

    // 别人的未标注草稿同样进组，超管可在首次建条冲突中补齐。
    let first = create_v3_with_complete_forms(&state, &pool, &owner).await;
    let first_id = first["word"]["id"].as_str().unwrap().to_owned();

    let mut body = entry_annotations_create_body(
        &state,
        &super_admin,
        "harbour",
        json!({"mode":"unified","common":"harbour"}),
    )
    .await;
    let key = Uuid::now_v7();
    let (status, required) = entry_annotations_submit(&state, &super_admin, key, &mut body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{required}");
    assert_eq!(
        required["meta"]["annotation_conflict"]["reason"], "required",
        "{required}"
    );
    let entries = required["meta"]["annotation_conflict"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 1, "{required}");
    assert_eq!(entries[0]["entry_id"], first_id);
    assert_eq!(entries[0]["created_by"], json!(owner_id));
    assert!(entries[0]["annotation"].is_null());

    // 只填自己那条：普通管理员到这步就建成了，超管不行。
    body["annotation"] = json!("2");
    body["annotation_updates"] = json!([]);
    let (status, still_required) =
        entry_annotations_submit(&state, &super_admin, key, &mut body).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "超管的可写集合是整组，只填自己那条不该放行：{still_required}"
    );
    assert_eq!(
        still_required["meta"]["annotation_conflict"]["reason"], "required",
        "{still_required}"
    );

    // 填满整组才建得成，且对方那条确实被写入——证明超管的写权限真的生效，
    // 而不是「碰巧没人校验」。
    body["annotation_updates"] = entry_annotations_updates(&required, &["1"]);
    let (status, created) = entry_annotations_submit(&state, &super_admin, key, &mut body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["word"]["annotation"], "2");
    let (status, peer) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{first_id}"),
        &owner,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{peer}");
    assert_eq!(
        peer["word"]["annotation"], "1",
        "超管应能写入别人的词条：{peer}"
    );
}

/// 别人的草稿也参与分组与查重，但普通管理员无权修改。
#[sqlx::test]
async fn entry_annotations_other_admins_drafts_are_read_only_and_unique(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner = token(&state, seed_admin(&pool).await);
    let outsider_id = seed_admin(&pool).await;
    let outsider = token(&state, outsider_id);
    let first = create_v3_with_complete_forms(&state, &pool, &owner).await;
    // owner 那条已经带标注，排除「因为对方没标注才不要求」的解释。
    let (status, labeled) = call(
        &state,
        Method::PATCH,
        &format!(
            "{ROOT}/entries/{}/annotation",
            first["word"]["id"].as_str().unwrap()
        ),
        &owner,
        None,
        Some(json!({"annotation":"1","base_annotation_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{labeled}");

    let mut body = entry_annotations_create_body(
        &state,
        &outsider,
        "harbour",
        json!({"mode":"unified","common":"harbour"}),
    )
    .await;
    let key = Uuid::now_v7();
    let (status, required) = entry_annotations_submit(&state, &outsider, key, &mut body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{required}");
    assert_eq!(required["code"], "annotation_conflict");
    assert_eq!(
        required["meta"]["annotation_conflict"]["entries"][0]["entry_id"],
        first["word"]["id"]
    );
    body["annotation"] = json!("1");
    body["annotation_updates"] = entry_annotations_updates(&required, &["1"]);
    let (status, duplicate) = entry_annotations_submit(&state, &outsider, key, &mut body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate}");
    assert_eq!(
        duplicate["meta"]["annotation_conflict"]["reason"],
        "duplicate"
    );
    sqlx::query("UPDATE admins SET role='admin' WHERE id=$1")
        .bind(outsider_id)
        .execute(&pool)
        .await
        .unwrap();
    body["annotation_updates"] = entry_annotations_updates(&required, &["3"]);
    let (status, denied) = entry_annotations_submit(&state, &outsider, key, &mut body).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    sqlx::query("UPDATE admins SET role='super_admin' WHERE id=$1")
        .bind(outsider_id)
        .execute(&pool)
        .await
        .unwrap();
    body["annotation"] = json!("2");
    body["annotation_updates"] = entry_annotations_updates(&required, &["1"]);
    let (status, created) = entry_annotations_submit(&state, &outsider, key, &mut body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["word"]["annotation"], "2");
    let (status, duplicate) = call(
        &state,
        Method::PATCH,
        &format!(
            "{ROOT}/entries/{}/annotation",
            created["word"]["id"].as_str().unwrap()
        ),
        &outsider,
        None,
        Some(json!({"annotation":"1","base_annotation_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate}");
    assert_eq!(
        duplicate["meta"]["annotation_conflict"]["reason"],
        "duplicate"
    );
}

#[sqlx::test]
async fn text_links_persist_both_english_fields_publish_and_clear(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    let admin = seed_admin(&pool).await;
    let bearer = token(&state, admin);
    let (target, publication_id) =
        create_published_v3_phrase(&state, &pool, &bearer, "mother up", json!([])).await;
    let component = resolved_component_json(&target, publication_id, "uk", "mother");
    let phrase_draft = create_v3_phrase_with_sense_components(
        &state,
        &bearer,
        "mother phrase",
        json!([component.clone()]),
    )
    .await;
    let (status, phrase) = publish_reviewed_v3(&state, &bearer, &phrase_draft).await;
    assert_eq!(status, StatusCode::CREATED, "{phrase}");
    let phrase_publication = current_publication_id(
        &pool,
        Uuid::parse_str(phrase["word"]["id"].as_str().unwrap()).unwrap(),
    )
    .await;
    let source =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["A mother sentence."]).await;
    let mut link = resolved_component_json(&target, publication_id, "uk", "mother");
    for field in [
        "state",
        "literal",
        "target_dialect",
        "target_form_type",
        "target_headword",
        "target_gloss",
    ] {
        link.as_object_mut().unwrap().remove(field);
    }
    link["source_segments"] = json!([{"start":2,"end":8,"surface":"mother"}]);
    let mut meanings = writable_v3_meanings(&source);
    meanings["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"] =
        json!([link.clone()]);
    let mut definition_link = link.clone();
    definition_link["id"] = json!(Uuid::now_v7());
    definition_link["via_phrase"] = json!({"word_id":phrase["word"]["id"],"publication_id":phrase_publication,"sense_id":phrase["word"]["meanings"]["pos"][0]["senses"][0]["id"],"component_id":component["id"]});
    let grammar_id = meanings["pos"][0]["grammar_structures"][0]["id"].clone();
    meanings["pos"][0]["senses"][0]["definitions"].as_array_mut().unwrap().push(json!({
        "id":Uuid::now_v7(), "level":"B1", "grammar_structure_id":grammar_id, "definition_mode":"en_sentence",
        "content":{"mode":"unified","common":{"id":Uuid::now_v7(),"origin":"manual","value":rich_text("A mother definition."),"text_links":[definition_link]}}
    }));
    for (field, forged) in [
        ("target_form_id", json!(Uuid::now_v7())),
        ("target_word_id", source["word"]["id"].clone()),
        ("target_gloss", json!("伪造快照")),
    ] {
        let mut invalid = meanings.clone();
        invalid["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"][0]
            [field] = forged;
        let (status, problem) = save_v3_meanings_raw(
            &state,
            &bearer,
            source["word"]["id"].as_str().unwrap(),
            source["word"]["revision"].as_i64().unwrap(),
            invalid,
        )
        .await;
        assert!(status.is_client_error(), "{field}: {problem}");
    }
    let mut invalid = meanings.clone();
    invalid["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["text_links"][0]["via_phrase"]
        ["component_id"] = json!(Uuid::now_v7());
    let (status, problem) = save_v3_meanings_raw(
        &state,
        &bearer,
        source["word"]["id"].as_str().unwrap(),
        source["word"]["revision"].as_i64().unwrap(),
        invalid,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    let saved = save_v3_meanings(&state, &bearer, &source, meanings).await;
    let entry_id = saved["word"]["id"].as_str().unwrap();
    let check = |body: &Value| {
        let sense = &body["word"]["meanings"]["pos"][0]["senses"][0];
        assert_eq!(
            sense["sentences"][0]["en_text"]["common"]["text_links"][0]["target_word_id"],
            target["word"]["id"]
        );
        assert_eq!(
            sense["definitions"][1]["content"]["common"]["text_links"][0]["target_word_id"],
            target["word"]["id"]
        );
        assert_eq!(
            sense["sentences"][0]["en_text"]["common"]["text_links"][0]["target_headword"],
            target["word"]["presentation"]["label"]
        );
    };
    check(&saved);
    assert!(
        saved["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["associations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["origin"] == "manual" && a["target_word_id"] == target["word"]["id"])
    );
    let (status, reread) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reread}");
    check(&reread);
    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    check(&published);
    let original_publication =
        current_publication_id(&pool, Uuid::parse_str(entry_id).unwrap()).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publication_sense_refs WHERE entry_id=$1 AND reference_kind='text_link'")
        .bind(Uuid::parse_str(entry_id).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(count, 3);

    // 旧客户端省略字段仅在正文未变时保留，显式 [] 则清空。
    let mut omitted = writable_v3_meanings(&published);
    omitted["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]
        .as_object_mut()
        .unwrap()
        .remove("text_links");
    omitted["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]
        .as_object_mut()
        .unwrap()
        .remove("text_links");
    let preserved = save_v3_meanings(&state, &bearer, &published, omitted.clone()).await;
    check(&preserved);
    omitted["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["value"] =
        rich_text("Changed mother sentence.");
    let (status, problem) = save_v3_meanings_raw(
        &state,
        &bearer,
        entry_id,
        preserved["word"]["revision"].as_i64().unwrap(),
        omitted.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    omitted["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"] = json!([]);
    omitted["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["text_links"] = json!([]);
    let cleared = save_v3_meanings(&state, &bearer, &preserved, omitted).await;
    assert!(cleared["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"].is_null());
    assert!(
        !cleared["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["associations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["origin"] == "manual")
    );
    // 发布清除后的版本，再切回旧版本，人工关联与快照一并恢复。
    let (status, cleared_publication) = publish_reviewed_v3(&state, &bearer, &cleared).await;
    assert_eq!(status, StatusCode::CREATED, "{cleared_publication}");
    let (status, restored) = rollback_v3_history(
        &state,
        &bearer,
        Uuid::parse_str(entry_id).unwrap(),
        original_publication,
        cleared_publication["word"]["revision"].as_i64().unwrap(),
        cleared_publication["word"]["lifecycle_revision"]
            .as_i64()
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{restored}");
    assert_ne!(
        current_publication_id(&pool, Uuid::parse_str(entry_id).unwrap()).await,
        original_publication
    );
    let (status, historical) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}/publications/{original_publication}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{historical}");
    assert_eq!(historical["publication"]["is_current"], false);
    check(&historical["publication"]);
    // 激活历史发布只切换生效指针，保留尚在编辑的草稿。
    assert!(restored["word"]["meanings"]["pos"][0]["senses"][0]["sentences"][0]["en_text"]["common"]["text_links"].is_null());
    // 经由短语只有正文引用，归档必须被 text_link 守卫阻止。
    let (status, blocked) = call(&state, Method::POST, &format!("{ROOT}/entries/{}/archive",phrase["word"]["id"].as_str().unwrap()), &bearer, Some(Uuid::now_v7()),
        Some(json!({"base_revision":phrase["word"]["revision"],"base_lifecycle_revision":phrase["word"]["lifecycle_revision"]}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert_eq!(blocked["code"], "entry_has_inbound_publication_refs");
    assert_eq!(
        blocked["meta"]["reference_locations"][0]["reference_kind"],
        "text_link"
    );
    }).await;
    assert_single_router(
        "text_links_persist_both_english_fields_publish_and_clear",
        router_stats,
    );
}

/// 词形步保存（save 意图）并带上 impact 端点给的确认 token；只关心 kind 校验，不走 complete。
async fn save_v3_forms_draft(
    state: &AppState,
    bearer: &str,
    entry_id: &str,
    base_revision: i64,
    content: Value,
) -> (StatusCode, Value) {
    let (status, impact) = call(
        state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/steps/forms/impact"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": base_revision,
            "content": content.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    let mut forms_input = json!({
        "schema_version": 3,
        "base_revision": base_revision,
        "intent": "save",
        "content": content
    });
    if let Some(token) = impact["confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["impact_confirmation_token"].as_str() {
        forms_input["confirmed_impact_token"] = json!(token);
    }
    if let Some(token) = impact["surface_match_page"]["surface_confirmation_token"].as_str() {
        forms_input["confirmed_surface_match_token"] = json!(token);
    }
    call(
        state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/forms"),
        bearer,
        None,
        Some(forms_input),
    )
    .await
}

async fn create_v3_skeleton(state: &AppState, bearer: &str, kind: &str, surface: &str) -> String {
    let (status, detection) = call(
        state,
        Method::POST,
        &format!("{ROOT}/detections"),
        bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "language": "en",
            "kind": kind,
            "surface": surface
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let (status, created) = historical_word(
        state,
        bearer,
        Uuid::now_v7(),
        json!({
            "schema_version": 3,
            "detection_id": detection["detection_id"],
            "kind": kind,
            "headwords": { "mode": "unified", "common": surface }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    created["word"]["id"].as_str().unwrap().to_owned()
}

#[sqlx::test]
async fn v3_entry_pos_must_match_entry_kind(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    sqlx::query(
        r#"
        INSERT INTO catalog.parts_of_speech (
            id, kind, code, name_zh, name_en, abbreviation, short_name_zh, full_name_en, sort_order
        ) VALUES ($1, 'phrase', 'phrase_noun', '名词', 'NOUN', 'n.', '名词', 'noun', 10)
        "#,
    )
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await
    .expect("插入短语名词应成功");

    // 短语词条挂单词词性：拦在词形保存，问题锚在 pos 节点上。
    let phrase_id = create_v3_skeleton(&state, &bearer, "phrase", "a piece of cake").await;
    let mut content = v3_forms_fixture_for("a piece of cake");
    let pos_id = content["pos"][0]["pos_id"].clone();
    let (status, body) = save_v3_forms_draft(&state, &bearer, &phrase_id, 1, content.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        has_issue(&body, "part_of_speech_kind_mismatch"),
        "应报 part_of_speech_kind_mismatch：{body}"
    );
    let issue = body["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "part_of_speech_kind_mismatch")
        .unwrap();
    assert_eq!(issue["node_id"], pos_id);
    assert_eq!(issue["field"], "pos");
    assert_eq!(issue["node_location"]["node_role"], "forms.pos");
    assert_eq!(issue["node_location"]["pos_id"], pos_id);
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_pos WHERE entry_id = $1")
            .bind(Uuid::parse_str(&phrase_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, 0, "校验失败不得写入 entry_pos");

    // 改选短语词性后保存成功，entry_pos 记下词条 kind。词形步走 complete，
    // 好让后面的词义 complete 校验可达。
    content["pos"][0]["pos"] = json!(PHRASE_NOUN);
    let (_, body) =
        save_v3_forms_after_impact(&state, &bearer, &phrase_id, 1, "complete", content).await;
    assert_eq!(body["word"]["kind"], "phrase", "{body}");
    let entry_kinds: Vec<String> =
        sqlx::query_scalar("SELECT entry_kind FROM lexicon.entry_pos WHERE entry_id = $1")
            .bind(Uuid::parse_str(&phrase_id).unwrap())
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(entry_kinds, vec!["phrase".to_owned()]);

    // 存量词条（迁移前建的短语词条挂着单词词性）由 complete 与发布路径兜住：
    // 直接把草稿里存的 pos 编码改成单词词性，模拟 NOT VALID 豁免下来的那批数据。
    let phrase_uuid = Uuid::parse_str(&phrase_id).unwrap();
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id = $1")
        .bind(phrase_uuid)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE lexicon.entry_editor_projection
         SET forms = replace(forms::text, $2, $3)::jsonb
         WHERE entry_id = $1",
    )
    .bind(phrase_uuid)
    .bind(PHRASE_NOUN)
    .bind("noun")
    .execute(&pool)
    .await
    .expect("把草稿里的短语词性改回单词词性应成功");
    let pos_id_after: Value = sqlx::query_scalar::<_, Value>(
        "SELECT forms -> 'pos' -> 0 -> 'pos_id'
         FROM lexicon.entry_editor_projection WHERE entry_id = $1",
    )
    .bind(phrase_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();

    let (status, body) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{phrase_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": revision,
            "intent": "complete",
            "content": phrase_meanings_fixture(pos_id_after.clone())
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        has_issue(&body, "part_of_speech_kind_mismatch"),
        "存量错配词条在 complete 校验时也必须被拦下：{body}"
    );
    let issue = body["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "part_of_speech_kind_mismatch")
        .unwrap();
    assert_eq!(
        issue["node_location"]["pos_id"], pos_id_after,
        "问题要能定位到出错的词性，否则前端只能归进「无位置」分组：{body}"
    );

    // 反向同样拦：单词词条挂短语词性。
    seed_dictionary_word(&pool, "harbour").await;
    let word_id = create_v3_skeleton(&state, &bearer, "word", "harbour").await;
    let mut content = v3_forms_fixture_for("harbour");
    content["pos"][0]["pos"] = json!("phrase_noun");
    let (status, body) = save_v3_forms_draft(&state, &bearer, &word_id, 1, content).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        has_issue(&body, "part_of_speech_kind_mismatch"),
        "单词词条挂短语词性也应报 part_of_speech_kind_mismatch：{body}"
    );
}

// ===== 短语词条只能挂短语词性（2026-09-12 起）；测试库没有短语词性种子，用到时补一个 =====

const PHRASE_NOUN: &str = "phrase_noun";

async fn seed_phrase_noun(pool: &PgPool) {
    sqlx::query(
        r#"
        INSERT INTO catalog.parts_of_speech (
            id, kind, code, name_zh, name_en, abbreviation, short_name_zh, full_name_en, sort_order
        ) VALUES ($1, 'phrase', $2, '名词', 'NOUN', 'n.', '名词', 'noun', 10)
        ON CONFLICT (code) DO NOTHING
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(PHRASE_NOUN)
    .execute(pool)
    .await
    .expect("补短语名词种子应成功");
}

/// 与 complete_v3_forms_fixture 同形，只是挂短语词性、两侧拼写换成短语本身。
fn phrase_forms_fixture(surface: &str) -> Value {
    let mut forms = complete_v3_forms_fixture();
    forms["pos"][0]["pos"] = json!(PHRASE_NOUN);
    for form in forms["pos"][0]["forms"].as_array_mut().unwrap() {
        form["regional_variants"]["uk"]["spelling"] = json!(surface);
        form["regional_variants"]["us"]["spelling"] = json!(surface);
    }
    forms
}

/// 短语名词下没配细分词性，词义的 sub_pos 留空（空串表示不选）。
fn phrase_meanings_fixture(pos_id: Value) -> Value {
    let mut meanings = complete_v3_meanings_fixture(pos_id);
    for sense in meanings["pos"][0]["senses"].as_array_mut().unwrap() {
        sense["sub_pos"] = json!("");
    }
    meanings
}

#[sqlx::test]
async fn component_target_search_pages_past_the_old_200_entry_cap_and_targets_a_late_entry(
    pool: PgPool,
) {
    let fixture_started = std::time::Instant::now();
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
        let admin_id = seed_admin(&pool).await;
        let bearer = token(&state, admin_id);
        let mut expected = HashSet::new();
        // 251 足以穿过旧版 200 词条总量窗口，同时避免把正常 CI 时间消耗在重复建稿发布上。
        // 开发阶段另以 1001 个真实发布词条 / 8008 候选完整跑过同一路径。
        // 测试池最多 5 条连接；4 个独立 fixture 并行，给请求内部查询留出余量。
        let surfaces = (0..251_u32)
            .map(|index| {
                let suffix = [index / 676, index / 26 % 26, index % 26]
                    .map(|n| char::from(b'a' + n as u8))
                    .iter()
                    .collect::<String>();
                format!("pagination harbour {suffix}")
            })
            .collect::<Vec<_>>();
        let (prototype, _) = create_v3_phrase_draft(&state, &bearer, &surfaces[0]).await;
        let prototype = Uuid::parse_str(&prototype).unwrap();
        let mut ids = vec![prototype];
        ids.extend(
            fixtures::seed_empty_v3_entries(&pool, prototype, &surfaces[0], &surfaces[1..]).await,
        );
        record_test_phase("component-pagination", "empty-fixture", fixture_started);
        let content_started = std::time::Instant::now();
        let words = stream::iter(ids.iter().zip(&surfaces))
            .map(|(id, surface)| {
                let state = &state;
                let bearer = &bearer;
                async move {
                    complete_v3_phrase_draft(
                        state,
                        bearer,
                        &id.to_string(),
                        phrase_forms_fixture(surface),
                    )
                    .await
                }
            })
            .buffered(4)
            .collect::<Vec<_>>()
            .await;
        let last_id = words.last().unwrap()["word"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        for word in &words {
            expected.insert(word["word"]["id"].as_str().unwrap().to_owned());
        }
        record_test_phase("component-pagination", "content-fixture", content_started);
        let publish_started = std::time::Instant::now();
        // 保留单条发布样本，其他独立词条用现有的 50 条批量发布能力准备。
        let (status, first) = publish_reviewed_v3(&state, &bearer, &words[0]).await;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        for batch in words[1..].chunks(50) {
            for word in batch {
                confirm_audio(&state, &bearer, word).await;
            }
            let (status, published) = call(
                &state,
                Method::POST,
                &format!("{ROOT}/entries/publications/batch"),
                &bearer,
                Some(Uuid::now_v7()),
                Some(batch3_input(&batch.iter().collect::<Vec<_>>())),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{published}");
            assert_eq!(published["words"].as_array().unwrap().len(), batch.len());
        }
        record_test_phase("component-pagination", "publish-fixture", publish_started);
        let mut cursor = None;
        let mut visited = HashSet::new();
        let mut candidate_keys = HashSet::new();
        let mut total = None;
        let mut last_next = None;
        let started = std::time::Instant::now();
        for _ in 0..200 {
            let mut input =
                json!({"schema_version": 3, "q": "pagination harbour", "page_size": 50});
            if let Some(value) = &cursor {
                input["cursor"] = json!(value);
            }
            let (status, page) = search_component_targets(&state, &bearer, input).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let page_total = page["total"].as_u64().unwrap();
            assert_eq!(*total.get_or_insert(page_total), page_total);
            let matches = page["matches"].as_array().unwrap();
            assert!(matches.len() <= 50);
            for candidate in matches {
                visited.insert(candidate["entry_id"].as_str().unwrap().to_owned());
                let key = format!(
                    "{}:{}:{}:{}:{}",
                    candidate["entry_id"],
                    candidate["publication_id"],
                    candidate["pos_id"],
                    candidate["base_form_id"],
                    candidate["matched_variant_id"]
                );
                assert!(candidate_keys.insert(key), "跨页候选重复：{candidate}");
            }
            last_next = page["next_cursor"].as_str().map(str::to_owned);
            assert_eq!(page["truncated"], json!(last_next.is_some()));
            if last_next.is_none() {
                break;
            }
            cursor = last_next.clone();
        }
        eprintln!(
            "251-entry search traversal: {:?}, {} candidates",
            started.elapsed(),
            candidate_keys.len()
        );
        assert!(last_next.is_none(), "必须遍历到末页");
        assert_eq!(visited, expected, "旧200词条窗口之外也必须可达");
        assert_eq!(
            candidate_keys.len(),
            2008,
            "保持 251 个词条的完整英美候选形状"
        );
        assert_eq!(candidate_keys.len() as u64, total.unwrap());
        let input =
            json!({"schema_version":3,"q":"pagination harbour","page_size":1,"entry_id":last_id});
        let (status, targeted) = search_component_targets(&state, &bearer, input.clone()).await;
        assert_eq!(status, StatusCode::OK, "{targeted}");
        assert_eq!(targeted["matches"][0]["entry_id"], last_id);
        let next = targeted["next_cursor"].as_str().expect("英美候选应能跨页");
        let mut changed = input.clone();
        changed["cursor"] = json!(next);
        changed["entry_id"] = json!(Uuid::now_v7());
        let (status, rejected) = search_component_targets(&state, &bearer, changed).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
        assert_eq!(rejected["field"], "cursor");
        for input in [
            json!({"schema_version":3,"q":"not a matching surface","entry_id":last_id}),
            json!({"schema_version":3,"q":"pagination harbour","entry_id":Uuid::now_v7()}),
        ] {
            let (status, empty) = search_component_targets(&state, &bearer, input).await;
            assert_eq!(status, StatusCode::OK, "{empty}");
            assert!(empty["matches"].as_array().unwrap().is_empty());
        }
        sqlx::query("UPDATE lexicon.entries SET archived_at = now() WHERE id = $1")
            .bind(Uuid::parse_str(&last_id).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let mut archived = input;
        archived["cursor"] = json!(next);
        let (status, empty) = search_component_targets(&state, &bearer, archived).await;
        assert_eq!(status, StatusCode::OK, "{empty}");
        assert!(empty["matches"].as_array().unwrap().is_empty());
        assert_eq!(empty["truncated"], false);
        assert!(empty.get("next_cursor").is_none());
        record_test_phase("component-pagination", "search-assertions", started);
    })
    .await;
    assert_eq!(router_stats.router_builds, 1);
    assert_eq!(
        router_stats.request_ids.len(),
        router_stats.requests.values().sum::<usize>()
    );
    eprintln!(
        "{}",
        json!({"ci_test": "component-pagination", "phase": "router-scope", "router_builds": router_stats.router_builds, "router_build_us": router_stats.router_build_us, "http_us_cumulative": router_stats.http_us, "requests": router_stats.requests, "unique_request_ids": router_stats.request_ids.len()})
    );
}

#[sqlx::test]
async fn v3_dedicated_form_group_binds_senses_publishes_and_clears_through_impact(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let created = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = created["word"]["id"].as_str().unwrap().to_owned();
    let entry_uuid = Uuid::parse_str(&entry_id).unwrap();
    let mut forms = created["word"]["forms"].clone();
    let pos_id = forms["pos"][0]["pos_id"].clone();
    let general_group_id = forms["pos"][0]["form_groups"][0]["id"].clone();
    // fixture 只有一个通用组挂两个原形；把第一个原形挪进新建的第 2 组（一形一组）。
    let dedicated_group_id = json!(Uuid::now_v7());
    let mut moved_membership = forms["pos"][0]["form_groups"][0]["members"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    assert_eq!(
        moved_membership["form_id"],
        forms["pos"][0]["forms"][0]["id"]
    );
    // 组员节点绑定在父组上，换组必须换新 id（旧组员节点随之移除，影响预览要求确认）。
    moved_membership["id"] = json!(Uuid::now_v7());
    forms["pos"][0]["form_groups"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": dedicated_group_id,
            "is_regular": false,
            "scope": "general",
            "dialect_rules": {"spelling_mode": "distinguish", "phonetic_mode": "distinguish"},
            "members": [moved_membership]
        }));

    // job 案例：第 2 组独立改成「拼写不区分、音标区分」并标为专用，第 1 组保持英美都区分。
    let uk_spelling = forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["spelling"].clone();
    forms["pos"][0]["forms"][0]["regional_variants"]["us"]["spelling"] = uk_spelling;
    forms["pos"][0]["form_groups"][1]["scope"] = json!("dedicated");
    forms["pos"][0]["form_groups"][1]["dialect_rules"] =
        json!({"spelling_mode": "unified", "phonetic_mode": "distinguish"});
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &entry_id,
        created["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    let groups = &saved["word"]["forms"]["pos"][0]["form_groups"];
    assert_eq!(groups[0]["scope"], "general");
    assert_eq!(
        groups[0]["dialect_rules"],
        json!({"spelling_mode": "distinguish", "phonetic_mode": "distinguish"})
    );
    assert_eq!(groups[1]["scope"], "dedicated");
    assert_eq!(
        groups[1]["dialect_rules"],
        json!({"spelling_mode": "unified", "phonetic_mode": "distinguish"})
    );
    let stored_groups: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT scope, spelling_mode, phonetic_mode FROM lexicon.v3_form_groups WHERE entry_id = $1 ORDER BY ordinal",
    )
    .bind(entry_uuid)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored_groups,
        [
            (
                "general".to_owned(),
                "distinguish".to_owned(),
                "distinguish".to_owned()
            ),
            (
                "dedicated".to_owned(),
                "unified".to_owned(),
                "distinguish".to_owned()
            )
        ]
    );
    let mut revision = saved["word"]["revision"].as_i64().unwrap();

    let mut meanings = complete_v3_meanings_fixture(pos_id);
    let mut special = meanings["pos"][0]["senses"][0].clone();
    special["id"] = json!(Uuid::now_v7());
    special["definitions"][0]["id"] = json!(Uuid::now_v7());
    special["definitions"][0]["content_id"] = json!(Uuid::now_v7());
    special["form_group_id"] = dedicated_group_id.clone();
    let special_sense_id = special["id"].clone();
    let special_sense_uuid = Uuid::parse_str(special_sense_id.as_str().unwrap()).unwrap();
    meanings["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(special);

    // 结构性错误草稿也拦：只能绑本词性的专用组。
    let mut bound_to_general = meanings.clone();
    bound_to_general["pos"][0]["senses"][1]["form_group_id"] = general_group_id;
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": revision,
            "intent": "save",
            "content": bound_to_general
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let issue = response["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "sense_form_group_invalid")
        .expect("绑定通用组必须拒绝");
    assert_eq!(issue["step"], "meanings");
    assert_eq!(issue["field"], "form_group_id");
    assert_eq!(issue["node_id"], special_sense_id);

    // 专用组没有任何词义绑定：complete 报出来并定位到组卡片。
    let mut unbound = meanings.clone();
    unbound["pos"][0]["senses"][1]
        .as_object_mut()
        .unwrap()
        .remove("form_group_id");
    let (status, _, response) = call_problem(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        json!({
            "schema_version": 3,
            "base_revision": revision,
            "intent": "complete",
            "content": unbound
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let issue = response["field_issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "dedicated_form_group_unused")
        .expect("专用组无人绑定时 complete 必须拒绝");
    assert_eq!(issue["step"], "forms");
    assert_eq!(issue["field"], "scope");
    assert_eq!(issue["node_id"], dedicated_group_id);
    assert_eq!(issue["node_location"]["form_group_id"], dedicated_group_id);

    let (status, meanings_saved) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": revision,
            "intent": "complete",
            "content": meanings.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{meanings_saved}");
    let senses = &meanings_saved["word"]["meanings"]["pos"][0]["senses"];
    assert!(
        senses[0].get("form_group_id").is_none(),
        "未绑定的词义省略字段：{senses}"
    );
    assert_eq!(senses[1]["form_group_id"], dedicated_group_id);
    let stored_binding: Option<Uuid> =
        sqlx::query_scalar("SELECT form_group_id FROM lexicon.senses WHERE id = $1")
            .bind(special_sense_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored_binding.map(|id| id.to_string()),
        dedicated_group_id.as_str().map(str::to_owned)
    );
    revision = meanings_saved["word"]["revision"].as_i64().unwrap();

    let (status, validation) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/validate"),
        &bearer,
        None,
        Some(json!({"schema_version": 3, "base_revision": revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validation}");
    assert_eq!(validation["valid"], true, "{validation}");

    confirm_audio(&state, &bearer, &meanings_saved).await;
    let (status, published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{entry_id}/publications"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(json!({"schema_version": 3, "base_revision": revision})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    revision = published["word"]["revision"].as_i64().unwrap();
    let snapshot: Value = sqlx::query_scalar(
        r#"
        SELECT publication.snapshot
        FROM lexicon.entries entry
        JOIN lexicon.entry_publications publication
          ON publication.id = entry.current_publication_id
        WHERE entry.id = $1
        "#,
    )
    .bind(entry_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        snapshot["forms"]["pos"][0]["form_groups"][1]["scope"],
        "dedicated"
    );
    assert_eq!(snapshot["forms"]["forms_format"], "shared_v1");
    let form_id = &snapshot["forms"]["pos"][0]["form_groups"][1]["members"][0]["form_id"];
    let binding = snapshot["forms"]["pos"][0]["forms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|form| &form["id"] == form_id)
        .unwrap();
    let content = snapshot["forms"]["contents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|content| content["id"] == binding["content_id"])
        .unwrap();
    assert_eq!(
        content["dialect_rules"],
        json!({"spelling_mode": "unified", "phonetic_mode": "distinguish"})
    );
    assert_eq!(
        snapshot["meanings"]["pos"][0]["senses"][1]["form_group_id"],
        dedicated_group_id
    );

    let (status, list) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries?page=1&page_size=20&q=harbour"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["words"][0]["dialects"],
        json!(["uk", "us"]),
        "任一变化组区分拼写 → 英美：{list}"
    );

    // 检索保留全词性词义供切换，但每个词形明确给出允许范围。
    let (status, candidates) = search_component_targets(
        &state,
        &bearer,
        json!({
            "schema_version": 3, "q": "harbour", "match": "exact"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{candidates}");
    for candidate in candidates["matches"].as_array().unwrap() {
        if candidate["entry_id"] != json!(entry_id) {
            continue;
        }
        assert!(candidate["publication_id"].is_string(), "{candidate}");
        assert_eq!(candidate["senses"].as_array().unwrap().len(), 2);
        for form in candidate["forms"].as_array().unwrap() {
            if form["form_id"] == published["word"]["forms"]["pos"][0]["forms"][0]["id"] {
                assert_eq!(form["allowed_sense_ids"], json!([special_sense_id]));
            } else {
                assert_eq!(form["allowed_sense_ids"].as_array().unwrap().len(), 2);
            }
        }
    }
    assert!(
        candidates["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| candidate["entry_id"] == json!(entry_id)),
        "target must be present: {candidates}"
    );

    let host =
        create_v3_phrase_with_sense_components(&state, &bearer, "harbour boundary", json!([]))
            .await;
    let host_id = host["word"]["id"].as_str().unwrap();
    let host_revision = host["word"]["revision"].as_i64().unwrap();
    let target_publication = current_publication_id(&pool, entry_uuid).await;
    // 第一原形属于专用组，默认取到的第一个通用词义不适用。
    let mut component = resolved_component_json(&published, target_publication, "uk", "harbour");
    let mut host_meanings = writable_v3_meanings(&host);
    host_meanings["pos"][0]["senses"][0]["component_usages"] = json!([component]);
    let (status, response) = save_v3_meanings_raw(
        &state,
        &bearer,
        host_id,
        host_revision,
        host_meanings.clone(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "wrong dedicated component must fail: {response}"
    );

    host_meanings["pos"][0]["senses"][0]["component_usages"] = json!([]);
    let invalid_link = text_link_json(&component, json!([{"start":2,"end":9,"surface":"harbour"}]));
    host_meanings["pos"][0]["senses"][0]["sentences"] = json!([sentence_with_text_links_json(
        &host,
        "A harbour sentence.",
        json!([invalid_link])
    )]);
    let (status, response) = save_v3_meanings_raw(
        &state,
        &bearer,
        host_id,
        host_revision,
        host_meanings.clone(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "wrong dedicated text link must fail: {response}"
    );

    component["target_sense_id"] = special_sense_id.clone();
    let valid_link = text_link_json(&component, json!([{"start":2,"end":9,"surface":"harbour"}]));
    host_meanings["pos"][0]["senses"][0]["component_usages"] = json!([component]);
    host_meanings["pos"][0]["senses"][0]["sentences"] = json!([sentence_with_text_links_json(
        &host,
        "A harbour sentence.",
        json!([valid_link])
    )]);
    let host_saved = save_v3_meanings(&state, &bearer, &host, host_meanings).await;
    // 模拟旧版本保存过的错误配对：发布也必须重新检查，不能只拦本次保存。
    let host_uuid = Uuid::parse_str(host_id).unwrap();
    let wrong_sense = published["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    for path in [
        vec![
            "pos",
            "0",
            "senses",
            "0",
            "component_usages",
            "0",
            "target_sense_id",
        ],
        vec![
            "pos",
            "0",
            "senses",
            "0",
            "sentences",
            "0",
            "en_text",
            "common",
            "text_links",
            "0",
            "target_sense_id",
        ],
    ] {
        sqlx::query("UPDATE lexicon.entry_editor_projection SET meanings = jsonb_set(meanings, $2::text[], $3::jsonb) WHERE entry_id = $1")
            .bind(host_uuid).bind(&path).bind(&wrong_sense).execute(&pool).await.unwrap();
        let (status, response) = publish_ready_v3(&state, &bearer, &host_saved).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "legacy mismatch must not publish: {response}"
        );
        sqlx::query("UPDATE lexicon.entry_editor_projection SET meanings = jsonb_set(meanings, $2::text[], $3::jsonb) WHERE entry_id = $1")
            .bind(host_uuid).bind(&path).bind(&special_sense_id).execute(&pool).await.unwrap();
    }
    let (status, host_published) = publish_reviewed_v3(&state, &bearer, &host_saved).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "correct dedicated targets must publish: {host_published}"
    );

    // 专用组改回通用：影响预览报出被清绑定的词义，确认后词义回到通用。
    let mut back_to_general = published["word"]["forms"].clone();
    back_to_general["pos"][0]["form_groups"][1]["scope"] = json!("general");
    let (impact, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &entry_id,
        revision,
        "complete",
        back_to_general,
    )
    .await;
    assert_eq!(impact["requires_confirmation"], true, "{impact}");
    assert!(
        impact["affected"].as_array().unwrap().iter().any(|item| {
            item["node_id"] == special_sense_id
                && item["node_type"] == "sense"
                && item["reason"] == "form_group_binding_cleared"
        }),
        "{impact}"
    );
    assert!(
        saved["word"]["meanings"]["pos"][0]["senses"][1]
            .get("form_group_id")
            .is_none()
    );
    let stored_binding: Option<Uuid> =
        sqlx::query_scalar("SELECT form_group_id FROM lexicon.senses WHERE id = $1")
            .bind(special_sense_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_binding, None);
    revision = saved["word"]["revision"].as_i64().unwrap();

    // 重新标专用并绑定，再把这个组连同它的词形删掉：同样先预览、确认后清绑定，词义本身保留。
    let mut dedicated_again = saved["word"]["forms"].clone();
    dedicated_again["pos"][0]["form_groups"][1]["scope"] = json!("dedicated");
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &entry_id,
        revision,
        "complete",
        dedicated_again,
    )
    .await;
    revision = saved["word"]["revision"].as_i64().unwrap();
    let (status, rebound) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": revision,
            "intent": "complete",
            "content": meanings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rebound}");
    revision = rebound["word"]["revision"].as_i64().unwrap();

    let mut removed = rebound["word"]["forms"].clone();
    removed["pos"][0]["form_groups"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    removed["pos"][0]["forms"].as_array_mut().unwrap().remove(0);
    let (impact, saved) =
        save_v3_forms_after_impact(&state, &bearer, &entry_id, revision, "complete", removed).await;
    let affected = impact["affected"].as_array().unwrap();
    assert!(
        affected
            .iter()
            .any(|item| item["node_id"] == dedicated_group_id && item["node_type"] == "form_group"),
        "{impact}"
    );
    assert!(
        affected.iter().any(|item| {
            item["node_id"] == special_sense_id && item["reason"] == "form_group_binding_cleared"
        }),
        "{impact}"
    );
    let senses = saved["word"]["meanings"]["pos"][0]["senses"]
        .as_array()
        .unwrap();
    assert_eq!(senses.len(), 2, "删组只清绑定，不删词义");
    assert!(senses[1].get("form_group_id").is_none());
    let (group_count, binding): (i64, Option<Uuid>) = sqlx::query_as(
        r#"
        SELECT
          (SELECT count(*) FROM lexicon.v3_form_groups WHERE entry_id = $1),
          (SELECT form_group_id FROM lexicon.senses WHERE id = $2)
        "#,
    )
    .bind(entry_uuid)
    .bind(special_sense_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(group_count, 1);
    assert_eq!(binding, None);
    }).await;
    assert_single_router(
        "v3_dedicated_form_group_binds_senses_publishes_and_clears_through_impact",
        router_stats,
    );
}

#[sqlx::test]
async fn v3_form_group_changes_invalidate_meanings_completion(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url())
        .await
        .expect("测试 Redis 连接池应能创建");
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let created = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let entry_id = created["word"]["id"].as_str().unwrap().to_owned();
    let pos_id = created["word"]["forms"]["pos"][0]["pos_id"].clone();
    let has_step = |word: &Value, step: &str| -> bool {
        word["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == step)
    };

    let meanings = complete_v3_meanings_fixture(pos_id);
    let (status, completed) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": created["word"]["revision"],
            "intent": "complete",
            "content": meanings.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert!(has_step(&completed, "meanings"));

    // 第 2 步新增一个专用组但还没有词义绑定它：词形保存照常成功，词义步不能再算完成。
    let mut forms = completed["word"]["forms"].clone();
    let mut dedicated_form = forms["pos"][0]["forms"][1].clone();
    dedicated_form["id"] = json!(Uuid::now_v7());
    for dialect in ["uk", "us"] {
        dedicated_form["regional_variants"][dialect]["id"] = json!(Uuid::now_v7());
        dedicated_form["regional_variants"][dialect]["pronunciations"][0]["id"] =
            json!(Uuid::now_v7());
    }
    let dedicated_group_id = Uuid::now_v7();
    forms["pos"][0]["form_groups"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": dedicated_group_id,
            "is_regular": false,
            "scope": "dedicated",
            "dialect_rules": {"spelling_mode": "distinguish", "phonetic_mode": "distinguish"},
            "members": [{"id": Uuid::now_v7(), "form_id": dedicated_form["id"]}]
        }));
    forms["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .push(dedicated_form);
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &entry_id,
        completed["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    assert!(has_step(&saved, "forms"));
    assert!(
        !has_step(&saved, "meanings"),
        "专用组无人绑定时词义步必须掉出完成：{}",
        saved["word"]["completed_steps"]
    );

    // 第 3 步给一个新词义绑上专用组，重新完成。
    let mut bound = meanings;
    let mut special = bound["pos"][0]["senses"][0].clone();
    special["id"] = json!(Uuid::now_v7());
    special["definitions"][0]["id"] = json!(Uuid::now_v7());
    special["definitions"][0]["content_id"] = json!(Uuid::now_v7());
    special["form_group_id"] = json!(dedicated_group_id);
    bound["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(special);
    let (status, rebound) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": saved["word"]["revision"],
            "intent": "complete",
            "content": bound.clone()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rebound}");
    assert!(has_step(&rebound, "meanings"));

    // 草稿保存把绑定清掉：保存本身不拦，但专用组又没人用了，词义步回到未完成。
    let mut unbound = bound;
    unbound["pos"][0]["senses"][1]
        .as_object_mut()
        .unwrap()
        .remove("form_group_id");
    let (status, drafted) = call(
        &state,
        Method::PUT,
        &format!("{ROOT}/entries/{entry_id}/steps/meanings"),
        &bearer,
        None,
        Some(json!({
            "schema_version": 3,
            "base_revision": rebound["word"]["revision"],
            "intent": "save",
            "content": unbound
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{drafted}");
    assert!(
        !has_step(&drafted, "meanings"),
        "草稿清掉绑定后词义步必须掉出完成：{}",
        drafted["word"]["completed_steps"]
    );
}

#[sqlx::test]
async fn v3_synthesis_survives_forms_meanings_publication_and_history(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let ((), router_stats) = with_test_router(&state, async {
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let draft = create_ready_v3_draft_with_sentences(
        &state,
        &pool,
        &bearer,
        &["A synthesis test sentence."],
    )
    .await;
    let entry_id = draft["word"]["id"].as_str().unwrap().to_owned();
    let entry_uuid: Uuid = entry_id.parse().unwrap();
    let (status, mut word) = publish_reviewed_v3(&state, &bearer, &draft).await;
    assert_eq!(status, StatusCode::CREATED, "{word}");
    let old_snapshot = current_publication_snapshot(&pool, entry_uuid).await;
    let old_publication: Uuid =
        sqlx::query_scalar("SELECT current_publication_id FROM lexicon.entries WHERE id=$1")
            .bind(entry_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    let path =
        if word["word"]["forms"]["pos"][0]["forms"][0]["regional_variants"]["mode"] == "common" {
            "/pos/0/forms/0/regional_variants/common/pronunciations/0"
        } else {
            "/pos/0/forms/0/regional_variants/uk/pronunciations/0"
        };
    assert!(
        word["word"]["forms"]
            .pointer(path)
            .unwrap()
            .get("synthesis")
            .is_none()
    );
    let mut prior_hash: Option<Vec<u8>> = None;
    for synthesis in [
        json!({"alphabet":"ipa","ipa":"kæt","ups":"K AE T"}),
        json!({"alphabet":"ups","ipa":"kæt","ups":"K AE T"}),
        json!({"alphabet":"ipa","use_spelling":false,"ipa":"","ups":"",
            "uk":{"ipa":"fɑː","ups":"F AA"},"us":{"ipa":"fɑɹ","ups":"F AA R"}}),
        json!({"alphabet":"ipa","use_spelling":false,"ipa":"","ups":"",
            "uk":{"ipa":"fɑː","ups":"F AA"},"us":{"ipa":"fɑɻ","ups":"F AA R"}}),
        json!({"alphabet":"ups","use_spelling":false,"ipa":"","ups":"",
            "uk":{"ipa":"fɑː","ups":"F AA"},"us":{"ipa":"fɑɻ","ups":"F AA R"}}),
        json!({"alphabet":"ups","use_spelling":true,"ipa":"","ups":"",
            "uk":{"ipa":"fɑː","ups":"F AA"},"us":{"ipa":"fɑɻ","ups":"F AA R"}}),
    ] {
        let mut forms = word["word"]["forms"].clone();
        forms.pointer_mut(path).unwrap()["synthesis"] = synthesis.clone();
        let (_, saved) = save_v3_forms_after_impact(
            &state,
            &bearer,
            &entry_id,
            word["word"]["revision"].as_i64().unwrap(),
            "complete",
            forms,
        )
        .await;
        let (status, reloaded) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries/{entry_id}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reloaded}");
        assert_eq!(
            reloaded["word"]["forms"].pointer(path).unwrap()["synthesis"],
            synthesis
        );
        let saved =
            save_v3_meanings(&state, &bearer, &saved, saved["word"]["meanings"].clone()).await;
        assert_eq!(
            saved["word"]["forms"].pointer(path).unwrap()["synthesis"],
            synthesis
        );
        let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
        assert_eq!(status, StatusCode::CREATED, "{published}");
        let snapshot = current_publication_snapshot(&pool, entry_uuid).await;
        let snapshot_forms = expanded_publication_forms(&snapshot);
        assert_eq!(
            snapshot_forms.pointer(path).unwrap()["synthesis"],
            synthesis
        );
        let pronunciation_id: Uuid = snapshot_forms.pointer(path).unwrap()["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let hash: Vec<u8> = sqlx::query_scalar("SELECT content_hash FROM lexicon.entry_publication_nodes WHERE publication_id=(SELECT current_publication_id FROM lexicon.entries WHERE id=$1) AND node_id=$2")
            .bind(entry_uuid).bind(pronunciation_id).fetch_one(&pool).await.unwrap();
        if let Some(previous) = prior_hash {
            assert_ne!(
                previous, hash,
                "changing only synthesis selection must change the pronunciation hash"
            );
        }
        prior_hash = Some(hash);
        word = published;
    }
    let preserved: Value =
        sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE id=$1")
            .bind(old_publication)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        preserved, old_snapshot,
        "historical snapshots must not be backfilled"
    );
    let (status, history) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{entry_id}/publications/{old_publication}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert!(!history.to_string().contains("\"synthesis\""));
    }).await;
    assert_single_router(
        "v3_synthesis_survives_forms_meanings_publication_and_history",
        router_stats,
    );
}

#[sqlx::test]
async fn v3_forms_atomically_bind_senses_without_breaking_existing_component_references(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is calm."])
            .await;
    let id = target["word"]["id"].as_str().unwrap();
    let revision = target["word"]["revision"].as_i64().unwrap();
    let mut forms = target["word"]["forms"].clone();
    let group_id = forms["pos"][0]["form_groups"][0]["id"].clone();
    let sense_id = target["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    let component = resolved_draft_component_json(&target, "uk", "harbour");
    create_v3_phrase_with_sense_components(&state, &bearer, "harbour binding", json!([component]))
        .await;
    forms["pos"][0]["form_groups"][0]["scope"] = json!("dedicated");
    let before = preview_v3_forms_impact(&state, &bearer, id, revision, &forms).await;
    assert!(!before["blocked_references"].as_array().unwrap().is_empty());
    let bindings = json!([{"sense_id": sense_id, "form_group_id": group_id}]);
    let (status, impact) = call(&state, Method::POST, &format!("{ROOT}/entries/{id}/steps/forms/impact"), &bearer, None, Some(json!({"schema_version":3,"base_revision":revision,"content":forms,"sense_bindings":bindings}))).await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert!(
        impact["blocked_references"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{impact}"
    );
    let mut input = forms_input_after_impact(&impact, revision, "save", forms.clone());
    input["sense_bindings"] = bindings;
    let (status, saved) = save_v3_forms_raw(&state, &bearer, id, input).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["word"]["forms"]["pos"][0]["form_groups"][0]["scope"],
        "dedicated"
    );
    assert_eq!(
        saved["word"]["meanings"]["pos"][0]["senses"][0]["form_group_id"],
        group_id
    );
    // Legacy single bindings survive a reversible migration and remain protected if an old writer
    // has not populated the new relation table yet.
    sqlx::raw_sql(include_str!(
        "../migrations/20260917120000_multi_group_sense_bindings.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260917120000_multi_group_sense_bindings.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let edge_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.sense_form_group_bindings WHERE entry_id=$1",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(edge_count, 1);
    sqlx::query("DELETE FROM lexicon.sense_form_group_bindings WHERE entry_id=$1")
        .bind(Uuid::parse_str(id).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let references = inbound_references_of(&state, &bearer, id).await;
    assert_eq!(
        references["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "form_group_sense_binding")
            .count(),
        1
    );
    let revision = saved["word"]["revision"].as_i64().unwrap();
    let (status, invalid) = save_v3_forms_raw(&state, &bearer, id, json!({"schema_version":3,"base_revision":revision,"intent":"save","content":forms,"sense_bindings":[{"sense_id":sense_id}]})).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "last binding must remain: {invalid}"
    );
    assert_eq!(
        entry_revision(&pool, Uuid::parse_str(id).unwrap()).await,
        revision
    );

    forms["pos"][0]["form_groups"][0]["scope"] = json!("general");
    let (status, impact) = call(&state, Method::POST, &format!("{ROOT}/entries/{id}/steps/forms/impact"), &bearer, None, Some(json!({"schema_version":3,"base_revision":revision,"content":forms,"sense_bindings":[{"sense_id":sense_id}]}))).await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    let mut input = forms_input_after_impact(&impact, revision, "save", forms);
    // 即使 reconcile 会得到相同解绑结果，也不能复用另一份命令的确认 token。
    let (status, rejected) = save_v3_forms_raw(&state, &bearer, id, input.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    input["sense_bindings"] = json!([{"sense_id":sense_id}]);
    let (status, reset) = save_v3_forms_raw(&state, &bearer, id, input).await;
    assert_eq!(status, StatusCode::OK, "{reset}");
    assert!(
        reset["word"]["meanings"]["pos"][0]["senses"][0]
            .get("form_group_id")
            .is_none()
    );
}

#[sqlx::test]
async fn v3_spelling_regularity_round_trips_without_group_or_dialect_leakage(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let admin_id = seed_admin(&pool).await;
    let bearer = token(&state, admin_id);
    let ready =
        create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &["The harbour is quiet."])
            .await;
    let id = ready["word"]["id"].as_str().unwrap();
    let mut content = ready["word"]["forms"].clone();
    content["pos"][0]["forms"][0]["regional_variants"]["uk"]["is_regular"] = json!(false);
    content["pos"][0]["forms"][0]["regional_variants"]["us"]["is_regular"] = json!(true);
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        ready["word"]["revision"].as_i64().unwrap(),
        "complete",
        content,
    )
    .await;
    let expected = saved["word"]["forms"].clone();
    assert_eq!(
        expected["pos"][0]["forms"][0]["regional_variants"]["uk"]["is_regular"],
        false
    );
    assert_eq!(
        expected["pos"][0]["forms"][0]["regional_variants"]["us"]["is_regular"],
        true
    );
    assert_eq!(
        expected["pos"][0]["forms"][1]["regional_variants"]["uk"]["is_regular"],
        true
    );
    let (status, loaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(loaded["word"]["forms"], expected);
    let uk_id = Uuid::parse_str(
        expected["pos"][0]["forms"][0]["regional_variants"]["uk"]["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let stored: Option<bool> =
        sqlx::query_scalar("SELECT is_regular FROM lexicon.v3_form_variants WHERE id=$1")
            .bind(uk_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, Some(false));
    // 缺字段的历史客户端重新保存，不得用旧组 true 覆盖独立的 false。
    let mut legacy = expected.clone();
    for form in legacy["pos"][0]["forms"].as_array_mut().unwrap() {
        for dialect in ["uk", "us"] {
            form["regional_variants"][dialect]
                .as_object_mut()
                .unwrap()
                .remove("is_regular");
        }
    }
    let (_, resaved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        saved["word"]["revision"].as_i64().unwrap(),
        "complete",
        legacy,
    )
    .await;
    assert_eq!(resaved["word"]["forms"], expected);
    let (status, published) = publish_reviewed_v3(&state, &bearer, &resaved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let snapshot = current_publication_snapshot(&pool, Uuid::parse_str(id).unwrap()).await;
    assert_eq!(expanded_publication_forms(&snapshot), expected);
    // 已写入新格式数据时拒绝回退，避免旧 DTO 无法读取以及独立标记丢失。
    let error = sqlx::raw_sql(include_str!(
        "../migrations/20260917180000_add_form_variant_regularity.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot rollback spelling regularity")
    );
}

#[sqlx::test]
async fn history_activation_preserves_unpublished_internal_sense_bindings(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let initial = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let (status, first) = publish_reviewed_v3(&state, &bearer, &initial).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let id = first["word"]["id"].as_str().unwrap();
    let entry_id = Uuid::parse_str(id).unwrap();
    let first_publication = current_publication_id(&pool, entry_id).await;
    let mut meanings = writable_v3_meanings(&first);
    meanings["pos"][0]["senses"][0]["definitions"][0]["content"] = rich_text("第二次发布文案");
    let second = save_v3_meanings(&state, &bearer, &first, meanings).await;
    let (status, second) = publish_reviewed_v3(&state, &bearer, &second).await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    assert_ne!(
        current_publication_id(&pool, entry_id).await,
        first_publication
    );
    let mut meanings = writable_v3_meanings(&second);
    let mut new_sense = meanings["pos"][0]["senses"][0].clone();
    let sense_id = Uuid::now_v7();
    new_sense["id"] = json!(sense_id);
    new_sense["definitions"][0]["id"] = json!(Uuid::now_v7());
    new_sense["definitions"][0]["content_id"] = json!(Uuid::now_v7());
    new_sense["definitions"][0]["content"] = rich_text("仅草稿新增的词义");
    meanings["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(new_sense);
    let draft = save_v3_meanings(&state, &bearer, &second, meanings).await;
    let mut forms = draft["word"]["forms"].clone();
    forms["pos"][0]["form_groups"][0]["scope"] = json!("dedicated");
    let bindings =
        json!([{"sense_id":sense_id,"form_group_ids":[forms["pos"][0]["form_groups"][0]["id"]]}]);
    let revision = draft["word"]["revision"].as_i64().unwrap();
    let (status, impact) = call(&state, Method::POST, &format!("{ROOT}/entries/{id}/steps/forms/impact"), &bearer, None,
        Some(json!({"schema_version":3,"base_revision":revision,"content":forms,"sense_bindings":bindings}))).await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    let mut input = forms_input_after_impact(&impact, revision, "save", forms);
    input["sense_bindings"] = bindings;
    let (status, bound) = save_v3_forms_raw(&state, &bearer, id, input).await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    let refs = inbound_references_of(&state, &bearer, id).await;
    assert!(
        refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "form_group_sense_binding"
                && item["target"]["sense_id"] == json!(sense_id))
    );
    let (status, activated) = rollback_v3_history(
        &state,
        &bearer,
        entry_id,
        first_publication,
        bound["word"]["revision"].as_i64().unwrap(),
        bound["word"]["lifecycle_revision"].as_i64().unwrap(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "草稿内部绑定不依赖当前发布快照：{activated}"
    );
    assert_ne!(
        current_publication_id(&pool, entry_id).await,
        first_publication
    );
    let (status, current) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["word"]["revision"], bound["word"]["revision"]);
    assert_eq!(current["word"]["forms"], bound["word"]["forms"]);
    assert_eq!(current["word"]["meanings"], bound["word"]["meanings"]);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.sense_form_group_bindings WHERE entry_id=$1 AND sense_id=$2",
    )
    .bind(entry_id)
    .bind(sense_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test]
async fn draft_sense_deletion_clears_its_own_group_bindings_and_retains_tombstone(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let word = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let id = word["word"]["id"].as_str().unwrap();
    let revision = word["word"]["revision"].as_i64().unwrap();
    let sense_id = word["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    let mut forms = word["word"]["forms"].clone();
    forms["pos"][0]["form_groups"][0]["scope"] = json!("dedicated");
    let bindings =
        json!([{"sense_id":sense_id,"form_group_ids":[forms["pos"][0]["form_groups"][0]["id"]]}]);
    let (status, impact) = call(&state, Method::POST, &format!("{ROOT}/entries/{id}/steps/forms/impact"), &bearer, None,
        Some(json!({"schema_version":3,"base_revision":revision,"content":forms,"sense_bindings":bindings}))).await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    let mut input = forms_input_after_impact(&impact, revision, "save", forms);
    input["sense_bindings"] = bindings;
    let (status, bound) = save_v3_forms_raw(&state, &bearer, id, input).await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    let mut meanings = writable_v3_meanings(&bound);
    meanings["pos"][0]["senses"] = json!([]);
    let (status, deleted) = call(&state, Method::PUT, &format!("{ROOT}/entries/{id}/steps/meanings"), &bearer, None,
        Some(json!({"schema_version":3,"base_revision":bound["word"]["revision"],"intent":"save","content":meanings}))).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert!(
        !deleted["word"]["completed_steps"]
            .as_array()
            .unwrap()
            .contains(&json!("meanings"))
    );
    let entry_id = Uuid::parse_str(id).unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.sense_form_group_bindings WHERE entry_id=$1",
    )
    .bind(entry_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
    let retired: bool = sqlx::query_scalar(
        "SELECT removed_from_draft_at IS NOT NULL FROM lexicon.nodes WHERE entry_id=$1 AND id=$2",
    )
    .bind(entry_id)
    .bind(Uuid::parse_str(sense_id.as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(retired);
    let (status, rejected) = publish_ready_v3(&state, &bearer, &deleted).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
}

#[sqlx::test]
async fn v3_multi_group_bindings_count_each_source_across_binding_changes(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let target = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let id = target["word"]["id"].as_str().unwrap();
    let mut forms = target["word"]["forms"].clone();
    let extra = v3_forms_fixture_for("harbour");
    let extra_group = extra["pos"][0]["form_groups"][0].clone();
    let first = forms["pos"][0]["form_groups"][0]["id"].clone();
    let second = extra_group["id"].clone();
    forms["pos"][0]["forms"]
        .as_array_mut()
        .unwrap()
        .extend(extra["pos"][0]["forms"].as_array().unwrap().clone());
    forms["pos"][0]["form_groups"]
        .as_array_mut()
        .unwrap()
        .push(extra_group);
    forms["pos"][0]["form_groups"][0]["scope"] = json!("dedicated");
    let last = forms["pos"][0]["form_groups"].as_array().unwrap().len() - 1;
    forms["pos"][0]["form_groups"][last]["scope"] = json!("dedicated");
    let sense_id = target["word"]["meanings"]["pos"][0]["senses"][0]["id"].clone();
    let mut word = target.clone();
    for ids in [json!([first, second]), json!([second]), json!([])] {
        if ids.as_array().unwrap().len() < 2 {
            forms["pos"][0]["form_groups"][0]["scope"] = json!("general");
        }
        if ids.as_array().unwrap().is_empty() {
            forms["pos"][0]["form_groups"][last]["scope"] = json!("general");
        }
        let revision = word["word"]["revision"].as_i64().unwrap();
        let bindings = json!([{"sense_id":sense_id,"form_group_ids":ids}]);
        let (status, impact) = call(&state, Method::POST, &format!("{ROOT}/entries/{id}/steps/forms/impact"), &bearer, None,
            Some(json!({"schema_version":3,"base_revision":revision,"content":forms,"sense_bindings":bindings}))).await;
        assert_eq!(status, StatusCode::OK, "{impact}");
        let mut input = forms_input_after_impact(&impact, revision, "save", forms.clone());
        input["sense_bindings"] = bindings;
        let (status, saved) = save_v3_forms_raw(&state, &bearer, id, input).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(
            saved["word"]["meanings"]["pos"][0]["senses"][0]["form_group_ids"],
            ids
        );
        if ids.as_array().unwrap().len() == 2 {
            let mut transaction = pool.begin().await.unwrap();
            let error = sqlx::raw_sql(include_str!(
                "../migrations/20260917120000_multi_group_sense_bindings.down.sql"
            ))
            .execute(&mut *transaction)
            .await
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("new binding JSON must be explicitly downgraded")
            );
            transaction.rollback().await.unwrap();
        }
        let references = inbound_references_of(&state, &bearer, id).await;
        let group_refs = references["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "form_group_sense_binding")
            .collect::<Vec<_>>();
        assert_eq!(
            group_refs.len(),
            ids.as_array().unwrap().len(),
            "{references}"
        );
        if !group_refs.is_empty() {
            assert_eq!(
                node_total(&references, &sense_id),
                Some(("sense", group_refs.len() as u64))
            );
            assert!(
                group_refs
                    .iter()
                    .all(|item| item["source"]["form_group_label"].is_string())
            );
        }
        // 前两轮继续验证多组绑定调整；最后一轮再删除词义，避免复用已经退休的节点 ID。
        if !group_refs.is_empty() {
            word = saved;
            continue;
        }
        let mut meanings = strip_response_only_sentence_fields(saved["word"]["meanings"].clone());
        meanings["pos"][0]["senses"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        let (status, deleted) = call(&state, Method::PUT, &format!("{ROOT}/entries/{id}/steps/meanings"), &bearer, None,
            Some(json!({"schema_version":3,"base_revision":saved["word"]["revision"],"intent":"save","content":meanings}))).await;
        assert_eq!(status, StatusCode::OK, "{deleted}");
        word = deleted;
    }
}

async fn batch3_word(state: &AppState, bearer: &str, surface: &str) -> Value {
    let id = create_legacy_v3_empty_skeleton(state, bearer, surface).await;
    let (_, forms) = save_v3_forms_after_impact(
        state,
        bearer,
        &id.to_string(),
        1,
        "complete",
        audio_forms(state, &id.to_string(), v3_forms_fixture_for(surface)).await,
    )
    .await;
    let meanings = complete_v3_meanings_fixture(forms["word"]["forms"]["pos"][0]["pos_id"].clone());
    save_v3_meanings(state, bearer, &forms, meanings).await
}

fn batch3_input(words: &[&Value]) -> Value {
    json!({"schema_version":3,"items":words.iter().map(|value| json!({"entry_id":value["word"]["id"],"base_revision":value["word"]["revision"],"base_lifecycle_revision":value["word"]["lifecycle_revision"]})).collect::<Vec<_>>()})
}

async fn batch3_state(pool: &PgPool) -> AppState {
    fixture_state(
        pool.clone(),
        platform::connect_redis(&test_redis_url()).await.unwrap(),
    )
    .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled())
}

#[sqlx::test]
async fn batch3_cycle_is_atomic_and_idempotent(pool: PgPool) {
    let state = batch3_state(&pool).await;
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let mut a = batch3_word(&state, &bearer, "alpha").await;
    let mut b = batch3_word(&state, &bearer, "beta").await;
    let mut content = writable_v3_meanings(&a);
    content["pos"][0]["senses"][0]["relations"] = json!([{"id":Uuid::now_v7(),"relation":"synonym","score":"80.00","target_word_id":b["word"]["id"],"target_sense_id":b["word"]["meanings"]["pos"][0]["senses"][0]["id"]}]);
    a = save_v3_meanings(&state, &bearer, &a, content).await;
    let mut content = writable_v3_meanings(&b);
    content["pos"][0]["senses"][0]["relations"] = json!([{"id":Uuid::now_v7(),"relation":"synonym","score":"80.00","target_word_id":a["word"]["id"],"target_sense_id":a["word"]["meanings"]["pos"][0]["senses"][0]["id"]}]);
    b = save_v3_meanings(&state, &bearer, &b, content).await;
    let (status, _) = publish_ready_v3(&state, &bearer, &a).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let key = Uuid::now_v7();
    for word in [&a, &b] {
        confirm_audio(&state, &bearer, word).await;
    }
    let input = batch3_input(&[&b, &a]);
    let (status, response) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/publications/batch"),
        &bearer,
        Some(key),
        Some(input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    assert_eq!(response["words"][0]["id"], b["word"]["id"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publications")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let bad_refs:i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publication_sense_refs r JOIN lexicon.entries e ON e.id=r.target_entry_id WHERE r.target_publication_id IS DISTINCT FROM e.current_publication_id").fetch_one(&pool).await.unwrap();
    assert_eq!(bad_refs, 0);
    let (status, replayed) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/publications/batch"),
        &bearer,
        Some(key),
        Some(input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replayed}");
    assert_eq!(replayed, response);
    let (status, _) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/publications/batch"),
        &bearer,
        Some(key),
        Some(batch3_input(&[&a])),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn batch3_failure_leaves_no_publication_side_effects(pool: PgPool) {
    let state = batch3_state(&pool).await;
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let a = batch3_word(&state, &bearer, "alpha").await;
    let b = batch3_word(&state, &bearer, "beta").await;
    for word in [&a, &b] {
        confirm_audio(&state, &bearer, word).await;
    }
    // Fail late, after earlier publication headers/nodes have been staged.
    sqlx::query("CREATE FUNCTION lexicon.reject_batch_test() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF EXISTS(SELECT 1 FROM lexicon.entry_publications) THEN RAISE EXCEPTION 'injected batch failure'; END IF; RETURN NEW; END $$").execute(&pool).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_batch_test BEFORE INSERT ON lexicon.entry_publications FOR EACH ROW EXECUTE FUNCTION lexicon.reject_batch_test()").execute(&pool).await.unwrap();
    let (status, _) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/publications/batch"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(batch3_input(&[&a, &b])),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publications")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let pointers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.entries WHERE current_publication_id IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pointers, 0);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM platform.outbox_events WHERE event_type='lexicon.entry_published.v3'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 0);
    let records:i64=sqlx::query_scalar("SELECT count(*) FROM platform.idempotency_records WHERE scope='lexicon.publication.batch.v3'").fetch_one(&pool).await.unwrap();
    assert_eq!(records, 0);
}

#[sqlx::test]
async fn batch3_permission_revocation_and_ownership(pool: PgPool) {
    let state = batch3_state(&pool).await;
    let owner = seed_admin_with_role(&pool, AdminRole::Admin).await;
    let other = seed_admin_with_role(&pool, AdminRole::Admin).await;
    let super_admin = seed_admin_with_role(&pool, AdminRole::SuperAdmin).await;
    let bearer = token(&state, owner);
    let word = batch3_word(&state, &bearer, "alpha").await;
    sqlx::query("UPDATE admins SET role='admin' WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key=ANY($2)")
        .bind(owner)
        .bind(tsz_rust::admin::permissions::LEGACY_PUBLICATION_KEYS)
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = publish_ready_v3(&state, &bearer, &word).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = publish_ready_v3(&state, &token(&state, other), &word).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let path = "/api/v1/admin/permission-changes".to_owned();
    let grant = json!({"catalog_version":tsz_rust::admin::permissions::catalog::catalog_version(),"targets":[{"admin_id":owner,"expected_version":0,"grant":["words.publish"],"revoke":[]}]});
    let (status, _) = call(
        &state,
        Method::POST,
        &path,
        &token(&state, other),
        None,
        Some(grant.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, response) = call(
        &state,
        Method::POST,
        &path,
        &token(&state, super_admin),
        None,
        Some(grant),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key=ANY(ARRAY['words.archive','words.restore'])")
        .bind(owner).execute(&pool).await.unwrap();
    for action in ["archive", "restore"] {
        for batch in [false, true] {
            let entry_id = word["word"]["id"].as_str().unwrap();
            let target = json!({"id": entry_id, "base_revision": word["word"]["revision"], "base_lifecycle_revision": word["word"]["lifecycle_revision"]});
            let (path, input) = if batch {
                (
                    format!("{ROOT}/entries/{action}-batch"),
                    json!({"entries": [target]}),
                )
            } else {
                (
                    format!("{ROOT}/entries/{entry_id}/{action}"),
                    json!({"base_revision": target["base_revision"], "base_lifecycle_revision": target["base_lifecycle_revision"]}),
                )
            };
            let (status, response) = call(
                &state,
                Method::POST,
                &path,
                &bearer,
                Some(Uuid::now_v7()),
                Some(input),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "发布权限不替代草稿归档/恢复动作权限：{response}"
            );
        }
    }
    let (status, published) = publish_reviewed_v3(&state, &bearer, &word).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let (status, revoked) = call(
        &state,
        Method::POST,
        &path,
        &token(&state, super_admin),
        None,
        Some(json!({"catalog_version":tsz_rust::admin::permissions::catalog::catalog_version(),"targets":[{"admin_id":owner,"expected_version":response["targets"][0]["permission_version"],"grant":[],"revoke":["words.publish"]}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    let (status, denied) = publish_ready_v3(&state, &bearer, &published).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "撤销具体发布权限立即生效：{denied}"
    );
    let (status,_) = call(&state,Method::POST,&format!("{ROOT}/entries/{}/archive",word["word"]["id"].as_str().unwrap()),&bearer,Some(Uuid::now_v7()),Some(json!({"base_revision":published["word"]["revision"],"base_lifecycle_revision":published["word"]["lifecycle_revision"]}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test(migrator = "PRE_RETIRE_MIGRATOR")]
async fn batch3_rollback_creates_history_without_changing_draft(pool: PgPool) {
    let state = batch3_state(&pool).await;
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let word = batch3_word(&state, &bearer, "alpha").await;
    let (status, published) = publish_reviewed_v3(&state, &bearer, &word).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let id = Uuid::parse_str(word["word"]["id"].as_str().unwrap()).unwrap();
    let original = current_publication_id(&pool, id).await;
    let snapshot = current_publication_snapshot(&pool, id).await;
    let mut meanings = writable_v3_meanings(&published);
    meanings["pos"][0]["senses"][0]["relations"] = json!([{"id":Uuid::now_v7(),"relation":"synonym","score":"80.00","pending_target_headword":"pending","pending_target_gloss":"待定"}]);
    let draft = save_v3_meanings(&state, &bearer, &published, meanings).await;
    let before:(Value,Value,i64,Option<Uuid>)=sqlx::query_as("SELECT p.forms,p.meanings,e.revision,e.draft_based_on_publication_id FROM lexicon.entries e JOIN lexicon.entry_editor_projection p ON p.entry_id=e.id WHERE e.id=$1").bind(id).fetch_one(&pool).await.unwrap();
    let key = Uuid::now_v7();
    let input = json!({"schema_version":3,"base_revision":draft["word"]["revision"],"base_lifecycle_revision":draft["word"]["lifecycle_revision"]});
    let path = format!("{ROOT}/entries/{id}/publications/{original}/rollback");
    let (status, response) = call(
        &state,
        Method::POST,
        &path,
        &bearer,
        Some(key),
        Some(input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let current = current_publication_id(&pool, id).await;
    assert_ne!(current, original);
    let after:(Value,Value,i64,Option<Uuid>)=sqlx::query_as("SELECT p.forms,p.meanings,e.revision,e.draft_based_on_publication_id FROM lexicon.entries e JOIN lexicon.entry_editor_projection p ON p.entry_id=e.id WHERE e.id=$1").bind(id).fetch_one(&pool).await.unwrap();
    assert_eq!(before, after);
    let old: Value =
        sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE id=$1")
            .bind(original)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old, snapshot);
    let source: Uuid = sqlx::query_scalar(
        "SELECT rollback_of_publication_id FROM lexicon.entry_publications WHERE id=$1",
    )
    .bind(current)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source, original);
    let (status, replayed) =
        call(&state, Method::POST, &path, &bearer, Some(key), Some(input)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(replayed, response);
    assert_eq!(current_publication_id(&pool, id).await, current);
    let current_version: i64 =
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(&pool)
            .await
            .unwrap();
    // Reach the older form-template guard without the newer sharing guard masking it.
    sqlx::query("DELETE FROM catalog.form_sharing_groups")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM catalog.form_sharing_settings")
        .execute(&pool)
        .await
        .unwrap();
    let down_error = tsz_rust::deployment_migrations::undo(&pool, 20260917180000, current_version)
        .await
        .unwrap_err();
    assert!(
        format!("{down_error:#}").contains("default form templates require manual recovery"),
        "{down_error:#}"
    );
    let mut audio_tx = pool.begin().await.unwrap();
    let audio_guard = sqlx::raw_sql(include_str!(
        "../migrations/20261029010000_publication_audio_reviews.down.sql"
    ))
    .execute(&mut *audio_tx)
    .await
    .unwrap_err();
    assert!(
        audio_guard
            .to_string()
            .contains("publication audio review receipts must be retained")
    );
    audio_tx.rollback().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let rollback_guard = sqlx::raw_sql(include_str!(
        "../migrations/20260922151000_lexicon_rollback_publications.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert!(
        rollback_guard
            .to_string()
            .contains("cannot revert while rollback publications exist")
    );
    tx.rollback().await.unwrap();
    let version: i64 =
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(version, current_version);
    assert_eq!(current_publication_id(&pool, id).await, current);
}

#[sqlx::test]
async fn batch3_text_and_via_phrase_use_new_publications(pool: PgPool) {
    let state = batch3_state(&pool).await;
    let bearer = token(&state, seed_admin(&pool).await);
    let target = batch3_word(&state, &bearer, "alpha").await;
    let component = resolved_draft_component_json(&target, "uk", "alpha");
    let phrase = create_v3_phrase_with_sense_components(
        &state,
        &bearer,
        "alpha phrase",
        json!([component.clone()]),
    )
    .await;
    let mut source = batch3_word(&state, &bearer, "gamma").await;
    let direct = text_link_json(&component, json!([{"start":0,"end":5,"surface":"alpha"}]));
    let mut via = direct.clone();
    via["id"] = json!(Uuid::now_v7());
    via["via_phrase"] = json!({"word_id":phrase["word"]["id"],"sense_id":phrase["word"]["meanings"]["pos"][0]["senses"][0]["id"],"component_id":component["id"]});
    let mut meanings = writable_v3_meanings(&source);
    meanings["pos"][0]["senses"][0]["sentences"] = json!([
        sentence_with_text_links_json(&source, "alpha is direct.", json!([direct])),
        sentence_with_text_links_json(&source, "alpha is via.", json!([via]))
    ]);
    source = save_v3_meanings(&state, &bearer, &source, meanings).await;
    for word in [&source, &phrase, &target] {
        confirm_audio(&state, &bearer, word).await;
    }
    // Missing an explicitly selected dependency must fail, with no partial publication.
    let (status, failed) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/publications/batch"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(batch3_input(&[&source, &phrase])),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{failed}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publications")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let (status, published) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/publications/batch"),
        &bearer,
        Some(Uuid::now_v7()),
        Some(batch3_input(&[&source, &phrase, &target])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let id = Uuid::parse_str(source["word"]["id"].as_str().unwrap()).unwrap();
    let snapshot = current_publication_snapshot(&pool, id).await;
    let target_pub = current_publication_id(
        &pool,
        Uuid::parse_str(target["word"]["id"].as_str().unwrap()).unwrap(),
    )
    .await;
    let phrase_pub = current_publication_id(
        &pool,
        Uuid::parse_str(phrase["word"]["id"].as_str().unwrap()).unwrap(),
    )
    .await;
    let sentences = &snapshot["meanings"]["pos"][0]["senses"][0]["sentences"];
    assert_eq!(
        sentences[0]["en_text"]["common"]["text_links"][0]["target_publication_id"],
        json!(target_pub)
    );
    assert_eq!(
        sentences[1]["en_text"]["common"]["text_links"][0]["via_phrase"]["publication_id"],
        json!(phrase_pub)
    );
    let refs:i64=sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publication_sense_refs WHERE entry_id=$1 AND reference_kind='text_link'").bind(id).fetch_one(&pool).await.unwrap();
    assert_eq!(refs, 3);
}

#[sqlx::test]
async fn batch3_opposite_order_concurrency_preserves_versions(pool: PgPool) {
    let state = batch3_state(&pool).await;
    let bearer = token(&state, seed_admin(&pool).await);
    let a = batch3_word(&state, &bearer, "alpha").await;
    let b = batch3_word(&state, &bearer, "beta").await;
    let path = format!("{ROOT}/entries/publications/batch");
    for word in [&a, &b] {
        confirm_audio(&state, &bearer, word).await;
    }
    let pair = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(
            call(
                &state,
                Method::POST,
                &path,
                &bearer,
                Some(Uuid::now_v7()),
                Some(batch3_input(&[&a, &b]))
            ),
            call(
                &state,
                Method::POST,
                &path,
                &bearer,
                Some(Uuid::now_v7()),
                Some(batch3_input(&[&b, &a]))
            )
        )
    })
    .await
    .expect("reverse selections must not deadlock");
    let statuses = [pair.0.0, pair.1.0];
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::CREATED)
            .count(),
        1,
        "{pair:?}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::CONFLICT)
            .count(),
        1,
        "{pair:?}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publications")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
}

#[sqlx::test]
async fn batch3_replaces_only_selected_published_inbound_sources(pool: PgPool) {
    let state = batch3_state(&pool).await;
    let ((), router_stats) = with_test_router(&state, async {
    let bearer = token(&state, seed_admin(&pool).await);
    let mut target = batch3_word(&state, &bearer, "alpha").await;
    let mut meanings = writable_v3_meanings(&target);
    let mut retained = meanings["pos"][0]["senses"][0].clone();
    retained["id"] = json!(Uuid::now_v7());
    retained["definitions"][0]["id"] = json!(Uuid::now_v7());
    retained["definitions"][0]["content_id"] = json!(Uuid::now_v7());
    meanings["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(retained);
    target = save_v3_meanings(&state, &bearer, &target, meanings).await;
    let (status, published) = publish_reviewed_v3(&state, &bearer, &target).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    target = published;
    let mut source = batch3_word(&state, &bearer, "beta").await;
    let relation = json!({"id":Uuid::now_v7(),"relation":"synonym","score":"80.00","target_word_id":target["word"]["id"],"target_sense_id":target["word"]["meanings"]["pos"][0]["senses"][0]["id"]});
    let mut meanings = writable_v3_meanings(&source);
    meanings["pos"][0]["senses"][0]["relations"] = json!([relation.clone()]);
    source = save_v3_meanings(&state, &bearer, &source, meanings).await;
    let (status, published) = publish_reviewed_v3(&state, &bearer, &source).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    source = published;
    let mut target_meanings = writable_v3_meanings(&target);
    target_meanings["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    target = save_v3_meanings(&state, &bearer, &target, target_meanings).await;
    let mut source_meanings = writable_v3_meanings(&source);
    source_meanings["pos"][0]["senses"][0]["relations"] = json!([]);
    source = save_v3_meanings(&state, &bearer, &source, source_meanings).await;
    for word in [&target, &source] {
        confirm_audio(&state, &bearer, word).await;
    }
    let (status, blocked) = publish_ready_v3(&state, &bearer, &target).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    // A batch-external saved draft still protects the old published target.
    let mut external = batch3_word(&state, &bearer, "gamma").await;
    let mut external_meanings = writable_v3_meanings(&external);
    let mut external_relation = relation;
    external_relation["id"] = json!(Uuid::now_v7());
    external_meanings["pos"][0]["senses"][0]["relations"] = json!([external_relation]);
    external = save_v3_meanings(&state, &bearer, &external, external_meanings).await;
    let path = format!("{ROOT}/entries/publications/batch");
    let (status, blocked) = call(
        &state,
        Method::POST,
        &path,
        &bearer,
        Some(Uuid::now_v7()),
        Some(batch3_input(&[&target, &source])),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    let mut repaired = writable_v3_meanings(&external);
    repaired["pos"][0]["senses"][0]["relations"] = json!([]);
    save_v3_meanings(&state, &bearer, &external, repaired).await;
    let (status, published) = call(
        &state,
        Method::POST,
        &path,
        &bearer,
        Some(Uuid::now_v7()),
        Some(batch3_input(&[&target, &source])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.entry_publications")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 4);
    }).await;
    assert_single_router(
        "batch3_replaces_only_selected_published_inbound_sources",
        router_stats,
    );
}

#[sqlx::test]
async fn initial_headword_backfill_preserves_duplicate_empty_drafts(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(create_legacy_v3_empty_skeleton(&state, &bearer, "backfillduplicateprobe").await);
    }
    sqlx::query("UPDATE lexicon.v3_entry_state SET initial_headwords=NULL, initial_headword_keys=NULL WHERE entry_id=ANY($1)")
        .bind(&ids[..2]).execute(&pool).await.unwrap();
    sqlx::query("UPDATE lexicon.entries SET detection_snapshot=jsonb_set(detection_snapshot, '{surface_match_page}', $2) WHERE id=$1")
        .bind(ids[0]).bind(historical_detection_page_without_creator_name(ids[2])).execute(&pool).await.unwrap();
    let report = tsz_rust::lexicon::v3_initial_headword_backfill::dry_run(&pool)
        .await
        .unwrap();
    assert_eq!(report.ready, 2);
    assert!(report.blockers.is_empty(), "{:?}", report.blockers);
    let applied =
        tsz_rust::lexicon::v3_initial_headword_backfill::apply(&pool, &report.manifest_digest)
            .await
            .unwrap();
    assert_eq!(applied.applied, 2);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM lexicon.v3_entry_state WHERE entry_id=ANY($1) AND initial_headwords ->> 'common'='backfillduplicateprobe'")
        .bind(&ids).fetch_one(&pool).await.unwrap();
    assert_eq!(count, 3);
}

fn historical_detection_page_without_creator_name(entry_id: Uuid) -> Value {
    let mut page = json!({
        "schema_version": 3,
        "snapshot_id": Uuid::now_v7(),
        "items": [],
        "total": 1,
        "matched_entry_contexts": [{
            "entry_id": entry_id,
            "created_by_name": "词库管理员",
            "presentation": {"label":"center","matched_surfaces":["center"],"strategy_version":"surface_summary_v1"},
            "pos_labels": ["noun"],
            "gloss_previews": [],
            "updated_at": "2026-09-29T00:00:00Z",
            "inbound_relations": {"total":0,"by_type":{"synonym":0,"antonym":0,"derivative":0},"previews":[],"truncated":false}
        }],
        "confirmation_reasons": ["unacknowledged_surface_matches"],
        "policy_name": "surface_warning_acknowledgement",
        "policy_epoch": 1,
        "continuation_policy": "enabled",
        "next_cursor": null,
        "surface_confirmation_token": "fixture-token"
    });
    serde_json::from_value::<tsz_rust::lexicon::dto::SurfaceMatchPageV3>(page.clone()).unwrap();
    page["matched_entry_contexts"][0]
        .as_object_mut()
        .unwrap()
        .remove("created_by_name");
    page
}

#[sqlx::test]
async fn retired_detection_cache_requires_redetection_instead_of_returning_unavailable(
    pool: PgPool,
) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis.clone())
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let surface = "retireddetectionprobe";
    let (status, mut detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &bearer,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"word","surface":surface})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detection}");
    let detection_id = detection["detection_id"].as_str().unwrap().to_owned();
    detection["surface_match_page"] =
        historical_detection_page_without_creator_name(Uuid::now_v7());
    let retired_key = format!("lexicon:detection:{actor}:{detection_id}");
    let mut connection = redis.get().await.unwrap();
    deadpool_redis::redis::cmd("DEL")
        .arg(format!("lexicon:detection:v3:{actor}:{detection_id}"))
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    deadpool_redis::redis::cmd("SET")
        .arg(&retired_key)
        .arg(serde_json::to_string(&detection).unwrap())
        .arg("EX")
        .arg(60)
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    let (status, rejected) = historical_word(&state, &bearer, Uuid::now_v7(), json!({"schema_version":3,"detection_id":detection_id,"kind":"word","headwords":{"mode":"unified","common":surface}}),
    ).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert_eq!(rejected["code"], "detection_mismatch");
    let mut body = entry_annotations_create_body(
        &state,
        &bearer,
        surface,
        json!({"mode":"unified","common":surface}),
    )
    .await;
    let (status, created) =
        entry_annotations_submit(&state, &bearer, Uuid::now_v7(), &mut body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    deadpool_redis::redis::cmd("DEL")
        .arg(retired_key)
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
}

#[sqlx::test]
async fn empty_draft_creation_requires_annotations_before_creating_independent_entry(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    for legacy in [false, true] {
        let surface = if legacy {
            "annotationlegacyprobe"
        } else {
            "annotationemptyprobe"
        };
        let first = create_legacy_v3_empty_skeleton(&state, &bearer, surface).await;
        if legacy {
            sqlx::query("UPDATE lexicon.v3_entry_state SET initial_headwords=NULL, initial_headword_keys=NULL WHERE entry_id=$1")
                .bind(first).execute(&pool).await.unwrap();
        }
        let mut body = entry_annotations_create_body(
            &state,
            &bearer,
            surface,
            json!({"mode":"unified","common":surface}),
        )
        .await;
        let key = Uuid::now_v7();
        let (status, required) = entry_annotations_submit(&state, &bearer, key, &mut body).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "same-name empty draft must require annotation: {required}"
        );
        assert_eq!(required["code"], "annotation_conflict");
        assert_eq!(
            required["meta"]["annotation_conflict"]["reason"],
            "required"
        );
        assert_eq!(
            required["meta"]["annotation_conflict"]["entries"][0]["entry_id"],
            first.to_string()
        );
        assert_eq!(
            required["meta"]["annotation_conflict"]["entries"][0]["presentation"]["label"],
            surface
        );
        body["annotation"] = json!("002");
        body["annotation_updates"] = entry_annotations_updates(&required, &["001"]);
        let (status, created) = entry_annotations_submit(&state, &bearer, key, &mut body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_ne!(created["word"]["id"], first.to_string());
        let (status, replay) = entry_annotations_submit(&state, &bearer, key, &mut body).await;
        assert_eq!(status, StatusCode::CREATED, "{replay}");
        assert_eq!(replay["word"]["id"], created["word"]["id"]);
        let (_, list) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries?q={surface}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(list["page"]["total"], 2);
        assert!(
            list["words"]
                .as_array()
                .unwrap()
                .iter()
                .all(|word| word["annotation_visible"] == true)
        );
        let (_, duplicate) = call(
            &state,
            Method::PATCH,
            &format!("{ROOT}/entries/{first}/annotation"),
            &bearer,
            None,
            Some(json!({"annotation":"002","base_annotation_revision":2})),
        )
        .await;
        assert_eq!(duplicate["code"], "annotation_conflict", "{duplicate}");
        assert_eq!(
            duplicate["meta"]["annotation_conflict"]["reason"],
            "duplicate"
        );
        let (status, archived) = call(
            &state,
            Method::POST,
            &format!("{ROOT}/entries/{first}/archive"),
            &bearer,
            Some(Uuid::now_v7()),
            Some(json!({"base_revision":1,"base_lifecycle_revision":1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{archived}");
        let (_, alone) = call(
            &state,
            Method::GET,
            &format!("{ROOT}/entries?q={surface}"),
            &bearer,
            None,
            None,
        )
        .await;
        assert_eq!(alone["words"].as_array().unwrap().len(), 1);
        assert_eq!(alone["words"][0]["annotation_visible"], false);
        assert_eq!(alone["words"][0]["annotation"], "002");
    }
}

#[sqlx::test]
async fn empty_draft_annotations_respect_dialect_kind_and_ownership(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner = token(&state, seed_admin(&pool).await);
    let outsider = token(&state, seed_admin(&pool).await);
    let ordinary = token(&state, seed_admin_with_role(&pool, AdminRole::Admin).await);
    let mut first_body = entry_annotations_create_body(
        &state,
        &owner,
        "annusprobe",
        json!({"mode":"distinguish","uk":"annukprobe","us":"annusprobe","source_dialect":"us"}),
    )
    .await;
    let (status, first) =
        entry_annotations_submit(&state, &owner, Uuid::now_v7(), &mut first_body).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let first_id = first["word"]["id"].as_str().unwrap();
    let mut swapped = entry_annotations_create_body(
        &state,
        &owner,
        "annukprobe",
        json!({"mode":"distinguish","uk":"annusprobe","us":"annukprobe","source_dialect":"us"}),
    )
    .await;
    let (status, swapped_entry) =
        entry_annotations_submit(&state, &owner, Uuid::now_v7(), &mut swapped).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "different dialect keys must not collide: {swapped_entry}"
    );
    let id = swapped_entry["word"]["id"].as_str().unwrap();
    let (_, archived) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/entries/{id}/archive"),
        &owner,
        Some(Uuid::now_v7()),
        Some(json!({"base_revision":1,"base_lifecycle_revision":1})),
    )
    .await;
    assert_eq!(archived["word"]["status"], "archived");
    let (_, phrase_detection) = call(
        &state,
        Method::POST,
        &format!("{ROOT}/detections"),
        &owner,
        None,
        Some(json!({"schema_version":3,"language":"en","kind":"phrase","surface":"annukprobe"})),
    )
    .await;
    let (status, phrase) = historical_word(&state, &owner, Uuid::now_v7(), json!({"schema_version":3,"kind":"phrase","detection_id":phrase_detection["detection_id"],"headwords":{"mode":"unified","common":"annukprobe"}})).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "different entry kinds must not collide: {phrase}"
    );
    let mut body = entry_annotations_create_body(
        &state,
        &outsider,
        "annukprobe",
        json!({"mode":"unified","common":"annukprobe"}),
    )
    .await;
    let key = Uuid::now_v7();
    let (status, required) = entry_annotations_submit(&state, &outsider, key, &mut body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{required}");
    assert_eq!(
        required["meta"]["annotation_conflict"]["entries"][0]["entry_id"],
        first_id
    );
    assert_eq!(
        required["meta"]["annotation_conflict"]["groups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        required["meta"]["annotation_conflict"]["groups"][0]["dialect_scope"],
        "uk"
    );
    body["annotation"] = json!("002");
    body["annotation_updates"] = json!([]);
    let (status, incomplete) = entry_annotations_submit(&state, &outsider, key, &mut body).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "super admin must label the existing empty draft: {incomplete}"
    );
    body["annotation_updates"] = entry_annotations_updates(&required, &["001"]);
    let mut ordinary_body = entry_annotations_create_body(
        &state,
        &ordinary,
        "annukprobe",
        json!({"mode":"unified","common":"annukprobe"}),
    )
    .await;
    ordinary_body["annotation"] = body["annotation"].clone();
    ordinary_body["annotation_updates"] = body["annotation_updates"].clone();
    let (status, forbidden) =
        historical_word(&state, &ordinary, Uuid::now_v7(), ordinary_body).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{forbidden}");
    assert_eq!(forbidden["code"], "entry_annotation_forbidden");
    let (status, created) = entry_annotations_submit(&state, &outsider, key, &mut body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
}

#[sqlx::test]
async fn first_forms_save_locks_the_initial_annotation_group_before_leaving_it(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let bearer = token(&state, seed_admin(&pool).await);
    let surface = "annotationlockprobe";
    let id = create_legacy_v3_empty_skeleton(&state, &bearer, surface).await;
    let mut gate = pool.begin().await.unwrap();
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('lexicon.surface:en:uk:' || $1, 0))",
    )
    .bind(surface)
    .execute(&mut *gate)
    .await
    .unwrap();
    let task_state = state.clone();
    let task_bearer = bearer.clone();
    let request = tokio::spawn(async move {
        call(&task_state, Method::PUT, &format!("{ROOT}/entries/{id}/steps/forms"), &task_bearer, None,
            Some(json!({"schema_version":3,"base_revision":1,"intent":"save","content":complete_v3_forms_fixture()}))).await
    });
    let mut waiting = false;
    for _ in 0..100 {
        waiting = sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND wait_event='advisory')")
            .fetch_one(&pool).await.unwrap();
        if waiting || request.is_finished() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    gate.commit().await.unwrap();
    let (status, saved) = request.await.unwrap();
    assert!(
        waiting,
        "first save must lock the departing initial annotation key"
    );
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut body = entry_annotations_create_body(
        &state,
        &bearer,
        surface,
        json!({"mode":"unified","common":surface}),
    )
    .await;
    let (status, created) =
        entry_annotations_submit(&state, &bearer, Uuid::now_v7(), &mut body).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "saved real base must replace the old initial group: {created}"
    );
    assert!(created["word"]["annotation"].is_null());
}

#[sqlx::test]
async fn v3_spelling_rich_roundtrips_and_preserves_legacy_writes(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let ready = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let id = ready["word"]["id"].as_str().unwrap();
    let path = "/pos/0/forms/0/regional_variants";
    let mut forms = ready["word"]["forms"].clone();
    for side in ["uk", "us"] {
        let variant = &mut forms.pointer_mut(path).unwrap()[side];
        let spelling = variant["spelling"].as_str().unwrap().to_owned();
        let mut liaison =
            json!({"type":"liaison","start":1,"end":spelling.chars().count(),"start_len":2});
        if side == "uk" {
            liaison["left_offset_pct"] = json!(15);
            liaison["right_offset_pct"] = json!(-20);
        }
        variant["spelling_rich"] = json!({"version":2,"text":spelling,"annotations":[
            {"type":"italic","start":0,"end":2}, liaison
        ]});
    }
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        ready["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    assert_eq!(saved["word"]["meanings"], ready["word"]["meanings"]);
    assert_eq!(
        saved["word"]["completed_steps"],
        ready["word"]["completed_steps"]
    );
    let expected = saved["word"]["forms"].clone();
    let variants = expected.pointer(path).unwrap();
    let adjusted = &variants["uk"]["spelling_rich"]["annotations"][1];
    assert_eq!(adjusted["left_offset_pct"], 15);
    assert_eq!(adjusted["right_offset_pct"], -20);
    let automatic = &variants["us"]["spelling_rich"]["annotations"][1];
    assert!(automatic.get("left_offset_pct").is_none());
    assert!(automatic.get("right_offset_pct").is_none());
    for side in ["uk", "us"] {
        assert_eq!(
            expected.pointer(path).unwrap()[side]["id"],
            ready["word"]["forms"].pointer(path).unwrap()[side]["id"]
        );
        assert_eq!(
            expected.pointer(path).unwrap()[side]["spelling"],
            ready["word"]["forms"].pointer(path).unwrap()[side]["spelling"]
        );
    }
    let (status, loaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(loaded["word"]["forms"], expected);
    let (status, legacy_view) = call_with_spelling_markup(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy_view}");
    let mut expected_legacy = expected.clone();
    for side in ["uk", "us"] {
        expected_legacy.pointer_mut(path).unwrap()[side]
            .as_object_mut()
            .unwrap()
            .remove("spelling_rich");
    }
    assert_eq!(legacy_view["word"]["forms"], expected_legacy);
    let mut legacy = expected.clone();
    for side in ["uk", "us"] {
        legacy.pointer_mut(path).unwrap()[side]
            .as_object_mut()
            .unwrap()
            .remove("spelling_rich");
    }
    let (_, preserved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        saved["word"]["revision"].as_i64().unwrap(),
        "complete",
        legacy,
    )
    .await;
    assert_eq!(preserved["word"]["forms"], expected);
    let (status, legacy_saved) = call_with_spelling_markup(
        &state, Method::PUT, &format!("{ROOT}/entries/{id}/steps/forms"), &bearer, None,
        Some(json!({"schema_version":3,"base_revision":preserved["word"]["revision"],"intent":"complete","content":expected_legacy})), false,
    ).await;
    assert_eq!(status, StatusCode::OK, "{legacy_saved}");
    assert_eq!(legacy_saved["word"]["forms"], expected_legacy);
    let (_, preserved) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(preserved["word"]["forms"], expected);
    let mut changed = expected.clone();
    changed.pointer_mut(path).unwrap()["uk"]
        .as_object_mut()
        .unwrap()
        .remove("spelling_rich");
    changed.pointer_mut(path).unwrap()["uk"]["spelling"] = json!("harbouring");
    let (_, changed) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        preserved["word"]["revision"].as_i64().unwrap(),
        "complete",
        changed,
    )
    .await;
    assert!(
        changed["word"]["forms"].pointer(path).unwrap()["uk"]
            .get("spelling_rich")
            .is_none()
    );
    assert_eq!(
        changed["word"]["forms"].pointer(path).unwrap()["us"]["spelling_rich"],
        expected.pointer(path).unwrap()["us"]["spelling_rich"]
    );
    let mut cleared = changed["word"]["forms"].clone();
    cleared.pointer_mut(path).unwrap()["us"]["spelling_rich"]["annotations"] = json!([]);
    let (_, cleared) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        changed["word"]["revision"].as_i64().unwrap(),
        "complete",
        cleared,
    )
    .await;
    assert_eq!(
        cleared["word"]["forms"].pointer(path).unwrap()["us"]["spelling_rich"]["annotations"],
        json!([])
    );
    let mut invalid = cleared["word"]["forms"].clone();
    invalid.pointer_mut(path).unwrap()["us"]["spelling_rich"]["text"] = json!("wrong text");
    let (status, problem) = call(&state,Method::PUT,&format!("{ROOT}/entries/{id}/steps/forms"),&bearer,None,
        Some(json!({"schema_version":3,"base_revision":cleared["word"]["revision"],"intent":"complete","content":invalid}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert!(
        problem.to_string().contains("spelling_rich_text_invalid"),
        "{problem}"
    );
    let (_, after) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(after["word"]["revision"], cleared["word"]["revision"]);
    assert_eq!(after["word"]["forms"], cleared["word"]["forms"]);
}

#[sqlx::test]
async fn v3_spelling_rich_publication_history_and_rollback_preserve_annotations(pool: PgPool) {
    publication_audio::with_generated_contract(async {

    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let ready = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let id = Uuid::parse_str(ready["word"]["id"].as_str().unwrap()).unwrap();
    let path = "/pos/0/forms/0/regional_variants/uk";
    let mut forms = ready["word"]["forms"].clone();
    let variant = forms.pointer_mut(path).unwrap();
    variant["spelling_rich"] = json!({"version":2,"text":variant["spelling"],"annotations":[{"type":"italic","start":0,"end":2},{"type":"liaison","start":1,"end":4}]});
    variant["spelling_speech"] = json!({"content":{"version":2,"text":variant["spelling"],"annotations":[]},"voice_profile":{"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":10}]}});
    variant["spelling_speech"]["voice_profile"] = generated_profile(
        &state,
        actor,
        variant["spelling_speech"]["voice_profile"].clone(),
        variant["spelling_speech"]["content"].clone(),
    )
    .await;
    let pronunciation = &mut variant["pronunciations"][0];
    pronunciation["actual_pron_rich"] = json!({"version":2,"text":pronunciation["actual_pron"],"annotations":[{"type":"liaison","start":0,"end":2,"bowl":{"curve_pct":-20,"right_tip_pct":-100}}]});
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &id.to_string(),
        ready["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    let (status, published) = publish_reviewed_v3(&state, &bearer, &saved).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let original = current_publication_id(&pool, id).await;
    let snapshot = current_publication_snapshot(&pool, id).await;
    let expected = expanded_publication_forms(&snapshot)
        .pointer(path)
        .unwrap()
        .clone();
    assert_eq!(
        expected,
        saved["word"]["forms"].pointer(path).unwrap().clone()
    );
    let liaison = &expected["pronunciations"][0]["actual_pron_rich"]["annotations"][0];
    assert_eq!(liaison["bowl"], json!({"curve_pct":-20,"right_tip_pct":-100}));
    let mut empty = published["word"]["forms"].clone();
    let variant = empty.pointer_mut(path).unwrap();
    variant["spelling_rich"]["annotations"] = json!([]);
    variant["spelling_speech"]["voice_profile"]["voices"] = json!([]);
    variant["pronunciations"][0]["actual_pron_rich"]["annotations"] = json!([]);
    let (_, changed) = save_v3_forms_after_impact(
        &state,
        &bearer,
        &id.to_string(),
        published["word"]["revision"].as_i64().unwrap(),
        "complete",
        empty,
    )
    .await;
    let (status, newer) = publish_reviewed_v3(&state, &bearer, &changed).await;
    assert_eq!(status, StatusCode::CREATED, "{newer}");
    let (status, history) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}/publications/{original}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(
        history["publication"]["word"]["forms"]
            .pointer(path)
            .unwrap(),
        &expected
    );
    let (status, rolled) = rollback_v3_history(
        &state,
        &bearer,
        id,
        original,
        newer["word"]["revision"].as_i64().unwrap(),
        newer["word"]["lifecycle_revision"].as_i64().unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{rolled}");
    assert_ne!(current_publication_id(&pool, id).await, original);
    assert_eq!(
        expanded_publication_forms(&current_publication_snapshot(&pool, id).await)
            .pointer(path)
            .unwrap(),
        &expected
    );
    let stored: Value =
        sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE id=$1")
            .bind(original)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, snapshot);
    let (_, draft) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(draft["word"]["forms"], newer["word"]["forms"]);

    }).await;
}

#[path = "lexicon_handler/sentence_formatting.rs"]
mod sentence_formatting;

#[sqlx::test]
async fn v3_independent_association_permission_preserves_text_and_owner_scope(pool: PgPool) {
    let state = AppState::for_test(pool.clone())
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner = seed_admin_with_role(&pool, AdminRole::Admin).await;
    let bearer = token(&state, owner);
    let initial = create_v3_forms_fixture(&state, &pool, &bearer, false, false).await;
    let mut forms = initial["word"]["forms"].clone();
    forms["pos"][0]["forms"][0]["regional_variants"]["uk"]["pronunciations"][0]["synthesis"] =
        json!({"alphabet":"ipa","ipa":"hɑːbə","ups":"","ipa_locale":"en-GB"});
    let (_, initial) = save_v3_forms_after_impact(
        &state,
        &bearer,
        initial["word"]["id"].as_str().unwrap(),
        initial["word"]["revision"].as_i64().unwrap(),
        "complete",
        forms,
    )
    .await;
    let id = initial["word"]["id"].as_str().unwrap();
    let mut meanings =
        complete_v3_meanings_fixture(initial["word"]["forms"]["pos"][0]["pos_id"].clone());
    meanings["pos"][0]["grammar_structures"][0]["variants"][0]["content"] =
        json!({"version":2,"text":"a harbour","annotations":[]});
    let saved = save_v3_meanings(&state, &bearer, &initial, meanings).await;
    sqlx::query(
        "DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.edit'",
    )
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'words.associate',$1) ON CONFLICT DO NOTHING").bind(owner).execute(&pool).await.unwrap();
    let mut linked = writable_v3_meanings(&saved);
    let form = &saved["word"]["forms"]["pos"][0]["forms"][0];
    linked["pos"][0]["grammar_structures"][0]["variants"][0]["form_links"] = json!([{
        "id":Uuid::now_v7(),"source_segments":[{"start":2,"end":9,"surface":"harbour"}],
        "target_word_id":id,"target_pos_id":saved["word"]["forms"]["pos"][0]["pos_id"],
        "target_form_id":form["id"],"target_variant_id":form["regional_variants"]["uk"]["id"],"target_dialect":"uk"
    }]);
    let path = format!("{ROOT}/entries/{id}/steps/meanings");
    let request = |content: Value| json!({"schema_version":3,"base_revision":saved["word"]["revision"],"intent":"save","content":content});
    let mut forged = linked.clone();
    forged["pos"][0]["grammar_structures"][0]["variants"][0]["content"]["text"] =
        json!("a changed harbour");
    let (status, result) = call(
        &state,
        Method::PUT,
        &path,
        &bearer,
        None,
        Some(request(forged)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{result}");
    let outsider = seed_admin_with_role(&pool, AdminRole::Admin).await;
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'words.associate',$1) ON CONFLICT DO NOTHING").bind(outsider).execute(&pool).await.unwrap();
    let other_bearer = token(&state, outsider);
    let (status, result) = call(
        &state,
        Method::PUT,
        &path,
        &other_bearer,
        None,
        Some(request(linked.clone())),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{result}");
    let (status, result) = call(
        &state,
        Method::PUT,
        &path,
        &bearer,
        None,
        Some(request(linked)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, persisted) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    let variant = &persisted["word"]["meanings"]["pos"][0]["grammar_structures"][0]["variants"][0];
    assert_eq!(variant["content"]["text"], "a harbour");
    assert_eq!(variant["form_links"].as_array().unwrap().len(), 1);
    assert_eq!(
        persisted["word"]["revision"].as_i64().unwrap(),
        saved["word"]["revision"].as_i64().unwrap() + 1
    );
}

#[sqlx::test]
async fn independent_edit_permissions_ignore_persisted_response_only_fields(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let owner = seed_admin_with_role(&pool, AdminRole::Admin).await;
    let bearer = token(&state, owner);
    let source = self_linked_definition_draft(&state, &pool, &bearer).await;
    let (target, _) =
        create_published_v3_phrase(&state, &pool, &bearer, "review target", json!([])).await;
    let writable = |word: &Value| {
        let mut content = writable_v3_meanings(word);
        let sense = &mut content["pos"][0]["senses"][0];
        for relation in sense["relations"].as_array_mut().unwrap() {
            for field in ["target_headword", "target_gloss", "target_status"] {
                relation.as_object_mut().unwrap().remove(field);
            }
        }
        for link in sense["definitions"][1]["content"]["common"]["text_links"]
            .as_array_mut()
            .unwrap()
        {
            link.as_object_mut().unwrap().remove("target_headword");
            link.as_object_mut().unwrap().remove("target_gloss");
        }
        content
    };
    let mut content = writable(&source);
    content["pos"][0]["senses"][0]["relations"] = json!([{"id":Uuid::now_v7(),"relation":"synonym","score":"80.00","target_word_id":target["word"]["id"],"target_sense_id":target["word"]["meanings"]["pos"][0]["senses"][0]["id"]}]);
    let saved = save_v3_meanings(&state, &bearer, &source, content).await;
    let id = saved["word"]["id"].as_str().unwrap();
    let stored: Value = sqlx::query_scalar(
        "SELECT meanings FROM lexicon.entry_editor_projection WHERE entry_id=$1",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(stored["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["text_links"][0]["target_headword"].is_string());
    assert!(stored["pos"][0]["senses"][0]["relations"][0]["target_headword"].is_string());
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.associate'").bind(owner).execute(&pool).await.unwrap();
    let mut edit = writable(&saved);
    edit["pos"][0]["senses"][0]["level"] = json!("B2");
    let (status, edited) = save_v3_meanings_raw(
        &state,
        &bearer,
        id,
        saved["word"]["revision"].as_i64().unwrap(),
        edit,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    sqlx::query(
        "DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.edit'",
    )
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'words.associate',$1)").bind(owner).execute(&pool).await.unwrap();
    let mut association = writable(&edited);
    association["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["text_links"] =
        json!([]);
    let (status, changed) = save_v3_meanings_raw(
        &state,
        &bearer,
        id,
        edited["word"]["revision"].as_i64().unwrap(),
        association,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let (_, reread) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(
        reread["word"]["meanings"]["pos"][0]["senses"][0]["relations"],
        edited["word"]["meanings"]["pos"][0]["senses"][0]["relations"]
    );
    assert_eq!(
        reread["word"]["meanings"]["pos"][0]["senses"][0]["level"],
        "B2"
    );
    assert!(reread["word"]["meanings"]["pos"][0]["senses"][0]["definitions"][1]["content"]["common"]["text_links"].as_array().is_none_or(Vec::is_empty));
}

#[path = "lexicon_handler/related_suggestions.rs"]
mod related_suggestions;

#[sqlx::test]
async fn v3_spelling_speech_roundtrips_independently_and_survives_legacy_saves(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let ready = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let id = ready["word"]["id"].as_str().unwrap();
    let path = "/pos/0/forms/0/regional_variants";
    let mut forms = ready["word"]["forms"].clone();
    let mut speech = json!({"content":{"version":2,"text":"hello there","annotations":[{"type":"pause","at":5,"duration_ms":500}]},"voice_profile":{"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":10,"pitch_semitones":2,"style":"cheerful"}]}});
    let mut uk = speech["content"].clone();
    uk["annotations"][0]["duration_ms"] = json!(10);
    speech["content_by_accent"] = json!({"uk": uk, "us": speech["content"]});
    for side in ["uk", "us"] {
        forms.pointer_mut(path).unwrap()[side]["spelling"] = json!("hello there");
        forms.pointer_mut(path).unwrap()[side]["spelling_speech"] = speech.clone();
    }
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        ready["word"]["revision"].as_i64().unwrap(),
        "save",
        forms,
    )
    .await;
    let expected = saved["word"]["forms"].clone();
    for side in ["uk", "us"] {
        assert_eq!(
            expected.pointer(path).unwrap()[side]["spelling_speech"],
            speech
        );
        assert_eq!(
            expected.pointer(path).unwrap()[side]["pronunciations"],
            ready["word"]["forms"].pointer(path).unwrap()[side]["pronunciations"]
        );
    }
    let (status, loaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(loaded["word"]["forms"], expected);
    let (_, legacy) = call_with_capabilities(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
        (true, true),
    )
    .await;
    for side in ["uk", "us"] {
        assert!(
            legacy["word"]["forms"].pointer(path).unwrap()[side]
                .get("spelling_speech")
                .is_none()
        );
    }
    let (_, preserved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        saved["word"]["revision"].as_i64().unwrap(),
        "save",
        legacy["word"]["forms"].clone(),
    )
    .await;
    assert_eq!(preserved["word"]["forms"], expected);
    let (status, legacy) = call_with_spelling_accent_capability(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
        (true, true, true, true),
        false,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let legacy_forms = legacy["word"]["forms"].clone();
    for side in ["uk", "us"] {
        let setting = &legacy_forms.pointer(path).unwrap()[side]["spelling_speech"];
        assert_eq!(setting["content"], speech["content"]);
        assert!(setting.get("content_by_accent").is_none());
    }
    let (_, retained) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        preserved["word"]["revision"].as_i64().unwrap(),
        "save",
        legacy_forms,
    )
    .await;
    assert_eq!(retained["word"]["forms"], expected);
    let mut cleared = expected;
    for side in ["uk", "us"] {
        cleared.pointer_mut(path).unwrap()[side]["spelling_speech"]["content_by_accent"]["uk"]["annotations"] =
            json!([]);
        cleared.pointer_mut(path).unwrap()[side]["spelling_speech"]["voice_profile"]["voices"] =
            json!([]);
    }
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        retained["word"]["revision"].as_i64().unwrap(),
        "save",
        cleared.clone(),
    )
    .await;
    let (_, loaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(loaded["word"]["forms"], cleared);
    assert_eq!(loaded["word"]["revision"], saved["word"]["revision"]);
}

#[sqlx::test]
async fn v3_phoneme_speech_roundtrips_and_survives_legacy_saves(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let ready = create_ready_v3_draft_with_sentences(&state, &pool, &bearer, &[]).await;
    let id = ready["word"]["id"].as_str().unwrap();
    let path = "/pos/0/forms/0/regional_variants";
    let mut forms = ready["word"]["forms"].clone();
    for region in ["uk", "us"] {
        let variant = &mut forms.pointer_mut(path).unwrap()[region];
        variant["spelling"] = json!("hello there");
        let speech = |duration| json!({"content":{"version":2,"text":"hello there","annotations":[{"type":"pause","at":5,"duration_ms":duration}]},"voice_profile":{"voices":[{"voice_id":region,"enabled":true,"rate_percent":10,"pitch_semitones":2,"style":"cheerful"}]}});
        variant["pronunciations"][0]["synthesis"] = json!({"alphabet":"ipa","ipa":"","ups":"","use_spelling":false,"uk":{"ipa":"həˈləʊ ðeə","ups":"H AX L O DH EH","ipa_speech":speech(500),"ups_speech":speech(1000)},"us":{"ipa":"həˈloʊ ðɛɹ","ups":"H AX L O DH EH R","ipa_speech":speech(1500),"ups_speech":speech(2000)}});
    }
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        ready["word"]["revision"].as_i64().unwrap(),
        "save",
        forms,
    )
    .await;
    let expected = saved["word"]["forms"].clone();
    let (status, loaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(loaded["word"]["forms"], expected);
    let (_, legacy) = call_with_phoneme_capabilities(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
        (true, true, true, false),
    )
    .await;
    for region in ["uk", "us"] {
        for side in ["uk", "us"] {
            for alphabet in ["ipa", "ups"] {
                assert!(legacy["word"]["forms"].pointer(path).unwrap()[region]["pronunciations"][0]["synthesis"][side].get(format!("{alphabet}_speech")).is_none());
            }
        }
    }
    let (_, preserved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        saved["word"]["revision"].as_i64().unwrap(),
        "save",
        legacy["word"]["forms"].clone(),
    )
    .await;
    assert_eq!(preserved["word"]["forms"], expected);
    let mut cleared = expected.clone();
    let speech = &mut cleared.pointer_mut(path).unwrap()["uk"]["pronunciations"][0]["synthesis"]["uk"]
        ["ipa_speech"];
    speech["content"]["annotations"] = json!([]);
    speech["voice_profile"]["voices"] = json!([]);
    let (_, saved) = save_v3_forms_after_impact(
        &state,
        &bearer,
        id,
        preserved["word"]["revision"].as_i64().unwrap(),
        "save",
        cleared.clone(),
    )
    .await;
    let (_, loaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(loaded["word"]["forms"], cleared);
    let mut invalid = cleared;
    invalid.pointer_mut(path).unwrap()["uk"]["pronunciations"][0]["synthesis"]["uk"]["ipa_speech"]
        ["content"]["text"] = json!("wrong");
    let (status, _) = call(&state, Method::PUT, &format!("{ROOT}/entries/{id}/steps/forms"), &bearer, None, Some(json!({"schema_version":3,"base_revision":saved["word"]["revision"],"intent":"save","content":invalid}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, loaded) = call(
        &state,
        Method::GET,
        &format!("{ROOT}/entries/{id}"),
        &bearer,
        None,
        None,
    )
    .await;
    assert_eq!(loaded["word"]["revision"], saved["word"]["revision"]);
}

#[sqlx::test]
async fn pre_a1_v3_requires_negotiation_for_existing_meanings(pool: PgPool) {
    let redis = platform::connect_redis(&test_redis_url()).await.unwrap();
    let state = fixture_state(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(SmartLexiconV3Flags::all_enabled());
    let actor = seed_admin(&pool).await;
    let bearer = token(&state, actor);
    let entry = create_v3_with_complete_forms(&state, &pool, &bearer).await;
    let id = entry["word"]["id"].as_str().unwrap();
    let path = format!("{ROOT}/entries/{id}/steps/meanings");
    let mut draft =
        complete_v3_meanings_fixture(entry["word"]["forms"]["pos"][0]["pos_id"].clone());
    let mut legacy = json!({"schema_version":3,"intent":"save","base_revision":entry["word"]["revision"],"content":draft});
    draft["pos"][0]["senses"][0]["level"] = json!("Pre-A1");
    draft["pos"][0]["senses"][0]["definitions"][0]["level"] = json!("Pre-A1");
    sqlx::query("UPDATE pre_a1_controls SET editing=true")
        .execute(&pool)
        .await
        .unwrap();
    let mut modern = legacy.clone();
    modern["content"] = draft.clone();
    let request = Request::builder()
        .method(Method::PUT)
        .uri(&path)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-tsz-next-pre-a1", "v1")
        .body(Body::from(modern.to_string()))
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let saved: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status, 200, "{saved}");
    legacy["base_revision"] = saved["word"]["revision"].clone();
    let (status, problem) = call(&state, Method::PUT, &path, &bearer, None, Some(legacy)).await;
    assert_eq!(status, 422, "{problem}");
    assert_eq!(problem["code"], "capability_unavailable");
    let forms = json!({"schema_version":3,"base_revision":saved["word"]["revision"],"intent":"save","content":entry["word"]["forms"]});
    let request = Request::builder()
        .method(Method::PUT)
        .uri(format!("{ROOT}/entries/{id}/steps/forms"))
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-tsz-next-pre-a1", "v1")
        .body(Body::from(forms.to_string()))
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let changed: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status, 200, "{changed}");
    let level:String=sqlx::query_scalar("SELECT meanings#>>'{pos,0,senses,0,level}' FROM lexicon.entry_editor_projection WHERE entry_id=$1").bind(Uuid::parse_str(id).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(level, "Pre-A1");
}
