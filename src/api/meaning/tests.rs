use super::{HEADER, negotiate};
use crate::api::{ApiJson, ApiQuery};
use axum::{
    Json, Router,
    body::Body,
    extract::DefaultBodyLimit,
    middleware::from_fn,
    routing::{get, post, put},
};
use http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

type Query = ApiQuery<std::collections::HashMap<String, String>>;

async fn draft(headers: HeaderMap, ApiJson(value): ApiJson<Value>) -> Json<Value> {
    assert!(headers.contains_key("x-tsz-next-sense-groups"));
    let original = &value["draft"]["senses"][0];
    assert_eq!(original["sense_group_id"], "id");
    if let Some(definitions) = original.get("definitions") {
        assert_eq!(
            definitions[0]["associations"][0]["target"]["target_sense_id"],
            "target"
        );
    }
    Json(json!({"draft":value["draft"], "creation_detection":{"senses":"opaque"}}))
}

async fn lookup(ApiQuery(query): Query) -> Json<Value> {
    assert_eq!(query["category"], "missing_sense");
    Json(json!({"items":[{"category":query["category"],"term":"missing_sense"}]}))
}

async fn generation(ApiJson(value): ApiJson<Value>) -> Json<Value> {
    assert_eq!(value["sections"], json!(["senses", "dialect"]));
    Json(json!({
        "proposals":{"senses":value["senses"],"groups":[{"sense":0,"name_en":"senses"}]},
        "steps":[{"section":"senses","error":"missing_senses"}]
    }))
}

fn router() -> Router {
    Router::new()
        .route(
            "/api/v1/admin/lexicon-next/entries/{id}",
            put(draft).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/api/v1/admin/lexicon-next/lookup-issues", get(lookup))
        .route(
            "/api/v1/admin/lexicon/sentences",
            get(|ApiQuery(query): Query| async move { Json(json!({"id":query.get("sense_id")})) }),
        )
        .route(
            "/api/v1/dictionary/feedback",
            post(|ApiJson(value): ApiJson<Value>| async move {
                assert_eq!(value["category"], "missing_sense");
                Json(json!({}))
            }),
        )
        .route(
            "/api/v1/admin/lexicon-next/entries/{id}/generation",
            post(generation),
        )
        .route_layer(from_fn(negotiate))
}

async fn call(
    method: &str,
    path: &str,
    version: Option<&str>,
    input: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(v) = version {
        request = request
            .header(HEADER, v)
            .header("x-tsz-next-meaning-groups", "v1");
    } else {
        request = request.header("x-tsz-next-sense-groups", "v1");
    }
    let response = router()
        .oneshot(request.body(Body::from(input.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let dimensions: Vec<_> = response
        .headers()
        .get_all(header::VARY)
        .iter()
        .flat_map(|value| value.to_str().unwrap().split(", "))
        .collect();
    assert!(dimensions.contains(&"X-TSZ-Meaning"));
    if path == "/api/v1/admin/lexicon-next/entries/id" {
        assert_eq!(
            dimensions.contains(&"X-TSZ-Next-Meaning-Groups"),
            version == Some("v1")
        );
        assert_eq!(
            dimensions.contains(&"X-TSZ-Next-Sense-Groups"),
            version != Some("v1")
        );
    }
    if status.is_success() && version.is_some() {
        assert_eq!(response.headers()[HEADER], "v1");
    }
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn version_keeps_old_clients_and_preserves_untyped_evidence_and_text() {
    const PATH: &str = "/api/v1/admin/lexicon-next/entries/id";
    let new = json!({"draft":{
        "headword":"sense",
        "meanings":[{"meaning_group_id":"id","definitions":[
            {"text":"senses","associations":[{"target":{"target_meaning_id":"target"}}]}
        ]}]
    }});
    let (status, body) = call("PUT", PATH, Some("v1"), new.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["draft"], new["draft"]);
    assert_eq!(body["creation_detection"], json!({"senses":"opaque"}));
    let old = json!({"draft":{"senses":[{"sense_group_id":"id"}]}});
    assert_eq!(
        call("PUT", PATH, None, old.clone()).await.1["draft"],
        old["draft"]
    );
    assert_eq!(
        call("PUT", PATH, Some("v2"), new).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let large = json!({"draft":{"meanings":[],"headword":"a".repeat(1024)}});
    assert_eq!(
        call("PUT", PATH, Some("v1"), large).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn query_values_keys_and_typed_enums_follow_the_same_protocol() {
    let (_, body) = call(
        "GET",
        "/api/v1/admin/lexicon-next/lookup-issues?category=missing%5Fmeaning",
        Some("v1"),
        Value::Null,
    )
    .await;
    assert_eq!(
        body["items"][0],
        json!({"category":"missing_meaning","term":"missing_sense"})
    );
    let (_, body) = call(
        "GET",
        "/api/v1/admin/lexicon/sentences?meaning_id=123",
        Some("v1"),
        Value::Null,
    )
    .await;
    assert_eq!(body["id"], "123");
    for uri in [
        "/api/v1/admin/lexicon/sentences?meaning_id=a&sense_id=b",
        "/api/v1/admin/lexicon-next/lookup-issues?category=missing_sense",
    ] {
        assert_eq!(
            call("GET", uri, Some("v1"), Value::Null).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call(
            "POST",
            "/api/v1/dictionary/feedback",
            Some("v1"),
            json!({"category":"missing_meaning"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let input = json!({"sections":["meanings","dialect"],"meanings":[{"gloss":"sense"}]});
    let (_, body) = call(
        "POST",
        "/api/v1/admin/lexicon-next/entries/id/generation",
        Some("v1"),
        input,
    )
    .await;
    assert_eq!(
        body,
        json!({"proposals":{"meanings":[{"gloss":"sense"}],"groups":[{"meaning":0,"name_en":"senses"}]},"steps":[{"section":"meanings","error":"missing_meanings"}]})
    );
}

#[test]
fn diagnosis_converts_only_structured_fields_and_leaves_messages_unchanged() {
    use super::rules::{CONTRACT, Direction};
    let mut problem = json!({
        "field":"draft.senses[0].sense_group_id",
        "detail":"a sense of place",
        "field_issues":[{
            "code":"sense_group_name_required","field":"sense_groups","message":"sense_groups",
            "node_location":{"node_role":"meanings.sense_group"}
        }],
        "meta":{"reference_locations":[{"target_sense_id":"id"}]}
    });
    CONTRACT
        .problem
        .project(&mut problem, Direction::Encode)
        .unwrap();
    assert_eq!(
        problem,
        json!({
            "field":"draft.meanings[0].meaning_group_id",
            "detail":"a sense of place",
            "field_issues":[{
                "code":"meaning_group_name_required","field":"meaning_groups","message":"sense_groups",
                "node_location":{"node_role":"meanings.meaning_group"}
            }],
            "meta":{"reference_locations":[{"target_meaning_id":"id"}]}
        })
    );
}

#[test]
fn negotiated_fields_require_the_declared_object_and_enum_shapes() {
    use super::rules::{CONTRACT, Direction};
    use http::Method;
    let save = CONTRACT
        .operation("/api/v1/admin/lexicon-next/entries/{id}", &Method::PUT)
        .unwrap()
        .request
        .as_ref()
        .unwrap();
    let generation = CONTRACT
        .operation(
            "/api/v1/admin/lexicon-next/entries/{id}/generation",
            &Method::POST,
        )
        .unwrap()
        .request
        .as_ref()
        .unwrap();
    for mut invalid in [
        json!([[], [], 1, {"senses":[]}]),
        json!({"draft":[{"meanings":[]}]}),
        json!({"draft":{"meanings":[[{"meaning_group_id":"x"}]]}}),
    ] {
        assert!(save.project(&mut invalid, Direction::Decode).is_err());
    }
    for (mode, mut input) in [
        (
            Direction::Decode,
            json!({"meanings":[],"sections":[{"senses":null}]}),
        ),
        (
            Direction::Legacy,
            json!({"senses":[],"sections":[{"meanings":null}]}),
        ),
        (Direction::Decode, json!({"sections":[["meanings"]]})),
    ] {
        assert!(generation.project(&mut input, mode).is_err());
    }
}
