use super::*;
use axum::{
    Json, Router,
    http::HeaderMap,
    response::IntoResponse,
    routing::{get, post},
};
use std::sync::{Arc, Mutex};

const SECTION: &[(&str, &str)] = &[("x-tsz-next-section-candidates", "v1")];
const EDIT_EXAMPLES: &[&str] = &[
    "words.access",
    "words.create",
    "words.edit",
    "sentences.access",
];

async fn with_agent(pool: PgPool, routes: Router) -> (AppState, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let mut state = AppState::for_test(pool);
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url,
        outbound_token: "local-test-service-token-000000000".into(),
        client: reqwest::Client::new(),
    }));
    (state, server)
}

fn generation(entry: &Value) -> Value {
    json!({
        "run_id":Uuid::now_v7(), "base_revision":entry["revision"], "snapshot_id":"a".repeat(64),
        "headword":"centre", "target":"en-GB","sections":["examples"],"existing_pos":[],"examples":[],
        "senses":[{"pos":"noun","gloss":"中心"}],
        "example_options":{"count":2,"levels":["A2","B1"],"scene":"城市","requirements":"简短","translate":true}
    })
}

#[sqlx::test]
async fn example_options_are_negotiated_and_preserved_for_generation_and_reuse(pool: PgPool) {
    let owner = admin(&pool, EDIT_EXAMPLES).await;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let dispatch = {
        let captured = captured.clone();
        move |headers: HeaderMap, Json(input): Json<Value>| {
            captured.lock().unwrap().push((headers, input.clone()));
            async move {
                let scope = &input["scope"];
                let mut proposals = json!({
                    "forms":[],"senses":[],"groups":[],"grammar":[],"definitions":[],"equivalents":[],
                    "relations":[],"dialect":[],"examples":[
                        {"sense":0,"text":"Where is the city centre?","level":"A2"},
                        {"sense":0,"text":"The centre is busy.","level":"B1"}
                    ],"translations":[]
                });
                if scope["example_options"]["translate"] == true {
                    proposals["translations"] = json!([{"example":1,"text":"市中心很热闹。"},{"example":0,"text":"市中心在哪里？"}]);
                }
                if scope["example_options"]["scene"] == "重复" {
                    proposals["translations"][1]["example"] = json!(1);
                }
                let result = json!({
                    "run_id":scope["run_id"], "snapshot_id":scope["snapshot_id"],"base_revision":scope["base_revision"],
                    "done":true,"requires_human_review":true,
                    "steps":[{"section":"examples","state":"completed","error":""}],"sources":[],"proposals":proposals
                });
                Json(result)
            }
        }
    };
    let source = Uuid::now_v7();
    let routes = Router::new()
        .route("/v2/lexicon/capability",get(||async { Json(json!({"generation":true,"example_review":true})) }))
        .route("/v2/lexicon/advance",post(dispatch.clone()))
        .route("/v2/lexicon/candidates",post(move |headers: HeaderMap, input: Json<Value>|{
            let result = dispatch(headers,input);
            async move {Json(json!({"candidate":{"source_run_id":source,"generated_at":"2026-11-30T10:00:00Z","result":result.await.0}}))}
        }));
    let (state, server) = with_agent(pool, routes).await;
    let headers = [
        ("x-tsz-next-generation", "v1"),
        ("x-tsz-next-example-review", "v1"),
    ];
    let capabilities =
        |headers| request(&state, owner, "GET", "/capabilities", &Value::Null, headers);
    assert!(
        capabilities(&headers[..1])
            .await
            .1
            .get("example_review")
            .is_none()
    );
    assert_eq!(capabilities(&headers).await.1["example_review"], true);

    let entry = create(&state, owner).await;
    let path = format!("/entries/{}/generation", entry["id"].as_str().unwrap());
    let input = generation(&entry);
    let mut legacy = input.clone();
    legacy.as_object_mut().unwrap().remove("example_options");
    let submit = async |body: &Value| request(&state, owner, "POST", &path, body, SECTION).await;
    assert_eq!(submit(&legacy).await.0, StatusCode::OK);
    let (status, result) = submit(&input).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["proposals"]["translations"][0]["example"], 1);
    let (status, lookup) = request(
        &state,
        owner,
        "POST",
        &format!("{path}/candidates"),
        &input,
        SECTION,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lookup}");
    assert_eq!(lookup["candidate"]["source_run_id"], json!(source));
    assert_eq!(lookup["candidate"]["result"], result);
    let mut auto = input.clone();
    auto["example_options"]["levels"] = json!([]);
    auto["example_options"]["translate"] = json!(false);
    assert_eq!(submit(&auto).await.0, StatusCode::OK);
    {
        let calls = captured.lock().unwrap();
        assert!(calls[0].1["scope"].get("example_options").is_none());
        for (headers, body) in &calls[1..3] {
            assert_eq!(headers["x-tsz-next-section-candidates"], "v1");
            assert_eq!(body["scope"]["example_options"], input["example_options"]);
            assert_eq!(body["scope"]["medium"], "zh-Hans");
        }
        assert_eq!(
            calls[3].1["scope"]["example_options"],
            auto["example_options"]
        );
    }
    for (pointer, value) in [
        ("/example_options", Value::Null),
        ("/example_options/count", json!(0)),
        ("/example_options/count", json!(13)),
        ("/example_options/levels", json!(["C3"])),
        ("/example_options/levels", json!(["A1", "A1"])),
        ("/example_options/scene", json!("字".repeat(501))),
        ("/example_options/requirements", json!("x".repeat(501))),
        ("/sections", json!(["examples", "translations"])),
        ("/examples", json!(["A sentence."])),
        ("/senses", json!([])),
        ("/senses", json!([input["senses"][0], input["senses"][0]])),
    ] {
        let mut invalid = input.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            submit(&invalid).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{pointer}"
        );
    }
    assert_eq!(captured.lock().unwrap().len(), 4);
    let mut duplicate = input;
    duplicate["example_options"]["scene"] = json!("重复");
    assert_eq!(submit(&duplicate).await.0, StatusCode::SERVICE_UNAVAILABLE);
    server.abort();
}

#[sqlx::test]
async fn legacy_agent_does_not_silently_drop_example_options(pool: PgPool) {
    let owner = admin(&pool, EDIT_EXAMPLES).await;
    let routes = Router::new()
        .route(
            "/v2/lexicon/capability",
            get(|| async { Json(json!({"generation":true})) }),
        )
        .route(
            "/v2/lexicon/advance",
            post(|| async { StatusCode::CONFLICT }),
        );
    let (state, server) = with_agent(pool, routes).await;
    let entry = create(&state, owner).await;
    let headers = [
        ("x-tsz-next-generation", "v1"),
        ("x-tsz-next-example-review", "v1"),
    ];
    assert_eq!(
        request(
            &state,
            owner,
            "GET",
            "/capabilities",
            &Value::Null,
            &headers
        )
        .await
        .1["example_review"],
        false
    );
    let path = format!("/entries/{}/generation", entry["id"].as_str().unwrap());
    let mut input = generation(&entry);
    assert_eq!(
        request(&state, owner, "POST", &path, &input, SECTION)
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    input.as_object_mut().unwrap().remove("example_options");
    assert_eq!(
        request(&state, owner, "POST", &path, &input, SECTION)
            .await
            .0,
        StatusCode::CONFLICT
    );
    server.abort();
}

#[sqlx::test]
async fn example_question_binds_permissions_scope_and_current_candidate_without_writes(
    pool: PgPool,
) {
    let owner = admin(&pool, EDIT_EXAMPLES).await;
    let outsider = admin(&pool, EDIT_EXAMPLES).await;
    let coworker = admin(
        &pool,
        &[
            "words.access",
            "words.edit",
            "words.edit_others",
            "sentences.access",
        ],
    )
    .await;
    let word_only = admin(&pool, &["words.access", "words.edit", "words.edit_others"]).await;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let routes = Router::new()
        .route("/v2/lexicon/capability",get(||async { Json(json!({"generation":true,"example_review":true})) }))
        .route("/v2/lexicon/example-assistant",post({
            let captured = captured.clone();
            let pool = pool.clone();
            move |headers: HeaderMap,Json(body): Json<Value>|{
                captured.lock().unwrap().push((headers,body.clone()));
                let pool = pool.clone();
                async move {
                    let mut output = json!({
                        "request_id":body["request_id"],"candidate_revision":body["candidate_revision"],
                        "result_type":"proposal","answer":"建议用简短句式。",
                        "changes":[{"field":"text","before":"We met in the centre.","after":"We met in town."},
                                   {"field":"level","before":"B1","after":"A2"},
                                   {"field":"translation","before":"","after":"我们在镇上见面了。"}],
                        "sources":[]
                    });
                    match body["question"].as_str().unwrap() {
                        "stale" => return (StatusCode::CONFLICT, Json(json!({"code":"candidate_stale"}))).into_response(),
                        "conflict" => return (StatusCode::CONFLICT, Json(json!({"code":"run_scope_changed"}))).into_response(),
                        "unknown" => return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"code":"result_unknown"}))).into_response(),
                        "request" => output["request_id"] = json!(Uuid::now_v7()),
                        "revision" => output["candidate_revision"] = json!(5),
                        "before" => output["changes"][0]["before"] = json!("Original text"),
                        "duplicate" => output["changes"][1] = output["changes"][0].clone(),
                        "empty" => output["changes"][2]["after"] = json!(" "),
                        "unchanged" => output["changes"][1]["after"] = json!("B1"),
                        "level" => output["changes"][1]["after"] = json!("C3"),
                        "answer" => output["result_type"] = json!("answer"),
                        "revoke" => {
                            sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.access'")
                                .bind(coworker).execute(&pool).await.unwrap();
                        }
                        _ => (),
                    }
                    Json(output).into_response()
                }
            }
        }));
    let (state, server) = with_agent(pool, routes).await;
    let entry = create(&state, owner).await;
    let id = entry["id"].as_str().unwrap();
    let path = format!("/entries/{id}/generation/example-assistant");
    let input = json!({
        "generation":generation(&entry),"request_id":Uuid::now_v7(),"source_run_id":Uuid::now_v7(),
        "candidate_revision":4,"target":{"index":1},
        "current":{"text":"We met in the centre.","level":"B1","translation":""},
        "question":"改写得更简单","history":[{"role":"user","content":"解释一下。"}]
    });
    let submit = async |body: &Value| request(&state, owner, "POST", &path, body, SECTION).await;
    let anonymous = Request::post(format!("{ROOT}{path}"))
        .header("content-type", "application/json")
        .body(Body::from(input.to_string()))
        .unwrap();
    assert_eq!(
        tsz_rust::router(state.clone())
            .oneshot(anonymous)
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    for actor in [outsider, word_only] {
        assert_eq!(
            request(&state, actor, "POST", &path, &input, SECTION)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(&state, owner, "POST", &path, &input, &[]).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for (pointer, value) in [
        ("/generation/sections", json!(["forms"])),
        ("/generation/senses", json!([])),
        ("/generation/examples", json!(["Unrelated."])),
        ("/target/index", json!(-1)),
        ("/current/text", json!(" ")),
        ("/current/level", json!("C3")),
        ("/current/translation", json!("字".repeat(501))),
        ("/source_run_id", json!(Uuid::nil())),
        (
            "/history",
            json!(vec![json!({"role":"user","content":"?"}); 7]),
        ),
    ] {
        let mut invalid = input.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            submit(&invalid).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{pointer}"
        );
    }
    let mut forced = input.clone();
    forced["generation"]["force_refresh"] = json!(true);
    assert_eq!(submit(&forced).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(captured.lock().unwrap().is_empty());
    let (status, output) = submit(&input).await;
    assert_eq!(status, StatusCode::OK, "{output}");
    assert_eq!(output["changes"][2]["after"], "我们在镇上见面了。");
    {
        let calls = captured.lock().unwrap();
        let (headers, body) = &calls[0];
        assert_eq!(headers["x-tsz-next-section-candidates"], "v1");
        assert_eq!(headers["x-tsz-next-shared-candidates"], "v1");
        let scope = &body["generation"]["scope"];
        assert_eq!(scope["actor_id"], json!(owner));
        assert_eq!(scope["entry_id"], id);
        assert_eq!(scope["medium"], "zh-Hans");
        assert_eq!(
            scope["example_options"],
            input["generation"]["example_options"]
        );
        assert!(body["generation"]["materials"].is_array());
        for key in [
            "request_id",
            "source_run_id",
            "target",
            "current",
            "question",
            "history",
            "candidate_revision",
        ] {
            assert_eq!(body[key], input[key], "{key}");
        }
    }
    for (question, code) in [
        ("stale", "revision_conflict"),
        ("conflict", "idempotency_conflict"),
    ] {
        let mut changed = input.clone();
        changed["question"] = json!(question);
        changed["request_id"] = json!(Uuid::now_v7());
        let (status, error) = submit(&changed).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error["code"], code);
    }
    for question in [
        "unknown",
        "request",
        "revision",
        "before",
        "duplicate",
        "empty",
        "unchanged",
        "level",
        "answer",
    ] {
        let mut changed = input.clone();
        changed["question"] = json!(question);
        changed["request_id"] = json!(Uuid::now_v7());
        assert_eq!(
            submit(&changed).await.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{question}"
        );
    }
    assert_eq!(submit(&input).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(captured.lock().unwrap().len(), 12);
    let mut revoked = input;
    revoked["question"] = json!("revoke");
    revoked["request_id"] = json!(Uuid::now_v7());
    revoked["generation"]
        .as_object_mut()
        .unwrap()
        .remove("example_options");
    assert_eq!(
        request(&state, coworker, "POST", &path, &revoked, SECTION)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(captured.lock().unwrap().len(), 13);
    let saved = call(
        &state,
        Some(owner),
        "GET",
        &format!("/entries/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(saved.1["revision"], entry["revision"]);
    server.abort();
}
