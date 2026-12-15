use super::*;
use std::sync::{Arc, Mutex};

#[sqlx::test]
async fn form_assistant_checks_access_and_rejects_stale_or_unsafe_proposals(pool: PgPool) {
    use axum::{Json, http::HeaderMap, response::IntoResponse, routing::post};

    let owner = admin(&pool, EDIT).await;
    let outsider = admin(&pool, EDIT).await;
    let coworker = admin(&pool, &["words.access", "words.edit", "words.edit_others"]).await;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let upstream = axum::Router::new().route("/v2/lexicon/form-assistant", post({
        let captured = captured.clone();
        let pool = pool.clone();
        move |headers: HeaderMap, Json(body): Json<Value>| {
            let pool = pool.clone();
            captured.lock().unwrap().push((headers, body.clone()));
            async move {
                let mut output = json!({
                    "request_id":body["request_id"], "candidate_revision":body["candidate_revision"],
                    "result_type":"proposal", "answer":"建议核对美音。",
                    "changes":[{"dialect":"us","field":"dict_phonetic","before":"x","after":"y"}],
                    "sources":[{"source":"词典","locator":"","excerpt":"centred","status":"found"}]
                });
                match body["question"].as_str().unwrap() {
                    "revoke" => {
                        sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.edit'")
                            .bind(coworker).execute(&pool).await.unwrap();
                    }
                    "explain" => {
                        output["result_type"] = json!("answer");
                        output["changes"] = json!([]);
                    }
                    "stale" => return (StatusCode::CONFLICT,Json(json!({"code":"candidate_stale"}))).into_response(),
                    "unknown" => return (StatusCode::SERVICE_UNAVAILABLE,Json(json!({"code":"result_unknown"}))).into_response(),
                    "request" => output["request_id"] = json!(Uuid::now_v7()),
                    "revision" => output["candidate_revision"] = json!(3),
                    "dialect" => output["changes"][0]["dialect"] = json!("uk"),
                    "field" => output["changes"][0]["field"] = json!("spelling"),
                    "before" => output["changes"][0]["before"] = json!("z"),
                    "blank" => output["changes"][0]["after"] = json!("  "),
                    "duplicate" => output["changes"] = json!([output["changes"][0],output["changes"][0]]),
                    "answer" => output["result_type"] = json!("answer"),
                    "source" => output["sources"][0]["status"] = json!("no_match"),
                    _ => (),
                }
                Json(output).into_response()
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let mut state = AppState::for_test(pool);
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url,
        outbound_token: "local-test-service-token-000000000".into(),
        client: reqwest::Client::new(),
    }));
    let entry = create(&state, owner).await;
    let id = entry["id"].as_str().unwrap();
    let path = format!("/entries/{id}/generation/assistant");
    let input = json!({
        "generation": {
            "run_id":Uuid::now_v7(), "base_revision":entry["revision"],"snapshot_id":"a".repeat(64),
            "studio_instructions":"先给常用词形",
            "headword":"centre","target":"en-GB","sections":["forms"],"existing_pos":[],"examples":[],"senses":[]
        },
        "source_run_id":Uuid::now_v7(), "request_id":Uuid::now_v7(), "candidate_revision":2,
        "target":{"pos":"verb","form_type":"past_participle","dialect":"us","field":"dict_phonetic"},
        "current":{"form_type":"past_participle","is_regular":true,
            "uk":{"spelling":"centred","dict_phonetic":"x"},"us":{"spelling":"centered","dict_phonetic":"x"}},
        "question":"只核对美音","history":[{"role":"user","content":"哪里有问题？"}]
    });
    for (actor, status) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(outsider), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            call(&state, actor, "POST", &path, input.clone()).await.0,
            status
        );
    }
    let submit = |body| call(&state, Some(owner), "POST", &path, body);
    let mut stale = input.clone();
    stale["generation"]["base_revision"] = json!(0);
    assert_eq!(submit(stale).await.0, StatusCode::CONFLICT);
    for (pointer, value) in [
        ("/generation/sections", json!(["senses"])),
        ("/current/form_type", json!("past_tense")),
        ("/question", json!(" ")),
        (
            "/history",
            json!(vec![json!({"role":"user","content":"?"}); 7]),
        ),
        ("/candidate_revision", json!(-1)),
        ("/target/field", Value::Null),
    ] {
        let mut invalid = input.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            submit(invalid).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{pointer}"
        );
    }
    assert!(captured.lock().unwrap().is_empty());
    let (status, output) = submit(input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{output}");
    assert_eq!(output["changes"][0]["after"], "y");
    {
        let calls = captured.lock().unwrap();
        let (headers, body) = &calls[0];
        assert_eq!(headers["x-tsz-next-shared-candidates"], "v1");
        assert_eq!(body["generation"]["scope"]["actor_id"], json!(owner));
        assert_eq!(
            body["generation"]["scope"]["studio_instructions"],
            "先给常用词形"
        );
        assert_eq!(body["generation"]["scope"]["entry_id"], id);
        assert!(body["generation"]["materials"].is_array());
        assert_eq!(body["source_run_id"], input["source_run_id"]);
        assert_eq!(body["target"], input["target"]);
        assert_eq!(body["current"], input["current"]);
    }
    for question in [
        "stale",
        "unknown",
        "request",
        "revision",
        "dialect",
        "field",
        "before",
        "blank",
        "duplicate",
        "answer",
        "source",
    ] {
        let mut changed = input.clone();
        changed["question"] = json!(question);
        changed["request_id"] = json!(Uuid::now_v7());
        let expected = if question == "stale" {
            StatusCode::CONFLICT
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        assert_eq!(submit(changed).await.0, expected, "{question}");
    }
    assert_eq!(submit(input.clone()).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(captured.lock().unwrap().len(), 12);
    let mut whole_row = input;
    whole_row["target"] = json!({"pos":"verb","form_type":"past_participle"});
    for (question, expected) in [
        ("explain", StatusCode::OK),
        ("revoke", StatusCode::FORBIDDEN),
    ] {
        whole_row["question"] = json!(question);
        whole_row["request_id"] = json!(Uuid::now_v7());
        let (status, output) = call(&state, Some(coworker), "POST", &path, whole_row.clone()).await;
        assert_eq!(status, expected, "{output}");
    }
    assert_eq!(captured.lock().unwrap().len(), 14);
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
