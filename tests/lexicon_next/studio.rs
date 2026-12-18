use super::*;
use axum::{
    Json, Router,
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use std::time::Duration;

fn question() -> Value {
    json!({
        "request_id":Uuid::now_v7(), "mode":"template", "question":"再写一个模板",
        "history":[{"role":"user","content":"给一个初稿"},{"role":"assistant","content":"初稿"}],
        "instructions":"使用短句", "references":[{"name":"语料","text":"A real example."}]
    })
}

async fn send(state: &AppState, actor: Uuid, method: &str, path: &str, body: &Value) -> Response {
    send_wire(state, actor, method, path, body.to_string()).await
}

async fn send_wire(
    state: &AppState,
    actor: Uuid,
    method: &str,
    path: &str,
    body: String,
) -> Response {
    let token = state.admin_token_manager.generate(actor, "admin").unwrap();
    let request = Request::builder()
        .method(method)
        .uri(format!("{ROOT}{path}"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    tsz_rust::router(state.clone())
        .oneshot(request)
        .await
        .unwrap()
}

#[sqlx::test]
async fn studio_requires_edit_access_before_parsing_or_dispatching(pool: PgPool) {
    let reader = admin(&pool, &["words.access"]).await;
    let state = AppState::for_test(pool);
    for (method, path) in [
        ("GET", "/studio"),
        ("PUT", "/studio"),
        ("POST", "/studio/chat"),
        ("POST", "/studio/yuque"),
        ("GET", "/studio/threads"),
        ("GET", "/studio/threads/id"),
        ("GET", "/studio/catalog"),
        ("POST", "/studio/changes"),
        ("POST", "/studio/estimate"),
        ("POST", "/studio/receipt"),
    ] {
        for (actor, status) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(reader), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(
                call(&state, actor, method, path, Value::Null).await.0,
                status
            );
        }
    }
}

#[sqlx::test]
async fn yuque_validates_the_public_link_without_dispatching_untrusted_requests(pool: PgPool) {
    let editor = admin(&pool, &["words.access", "words.edit"]).await;
    let state = AppState::for_test(pool);
    let read = |input| call(&state, Some(editor), "POST", "/studio/yuque", input);
    let (status, error) = read(json!({"url":"https://www.yuque.com@localhost/a/b/c"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["code"], "invalid_request_body");
    assert_eq!(error["meta"]["code"], "yuque_invalid_url");
    let extra = json!({"url":"https://www.yuque.com/a/b/c", "token":"unexpected"});
    assert_eq!(read(extra).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        read(json!({"url":"a".repeat(17 * 1024)})).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[sqlx::test]
async fn private_document_first_write_and_updates_are_compare_and_swap(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let other = admin(&pool, &["words.access", "words.edit", "words.edit_others"]).await;
    let state = AppState::for_test(pool);
    let get = |actor| call(&state, Some(actor), "GET", "/studio", Value::Null);
    let initial = json!({"revision":0,"document":""});
    assert_eq!(get(owner).await, (StatusCode::OK, initial.clone()));
    let save = |actor, revision, text: &str| {
        call(
            &state,
            Some(actor),
            "PUT",
            "/studio",
            json!({"revision":revision,"document":text}),
        )
    };
    assert_eq!(save(owner, 1, "{}").await.0, StatusCode::CONFLICT);
    for revision in [0, 1] {
        let (a, b) = tokio::join!(
            save(owner, revision, r#"{"a":1}"#),
            save(owner, revision, r#"{"b":2}"#)
        );
        let (win, lose, expected) = if a.0 == StatusCode::OK {
            (a, b, r#"{"a":1}"#)
        } else {
            (b, a, r#"{"b":2}"#)
        };
        assert_eq!(
            win,
            (
                StatusCode::OK,
                json!({"revision":revision+1,"document":expected})
            )
        );
        assert_eq!(lose.0, StatusCode::CONFLICT);
        assert_eq!(get(owner).await, win);
    }
    assert_eq!(get(other).await, (StatusCode::OK, initial));
    assert_eq!(save(other, 0, "{}").await.0, StatusCode::OK);
    let response = send(&state, owner, "GET", "/studio", &Value::Null).await;
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    assert_eq!(get(owner).await.1["revision"], 2);
}

#[sqlx::test]
async fn document_limit_counts_decoded_utf8_bytes_and_preserves_json_verbatim(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let save = |body| call(&state, Some(actor), "PUT", "/studio", body);
    for invalid in [
        json!({"revision":-1,"document":"{}"}),
        json!({"revision":0,"document":"{"}),
        json!({"revision":0,"document":"{}","actor_id":actor}),
    ] {
        assert_eq!(save(invalid).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let limit = 32 * 1024 * 1024;
    let document = format!("\"{}汉\"", "\\\\".repeat((limit - 6) / 2)) + " ";
    assert_eq!(document.len(), limit);
    assert_eq!(
        save(json!({"revision":0,"document":format!("{document} ")}))
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let result = save(json!({"revision":0,"document":document})).await;
    assert_eq!(result.0, StatusCode::OK);
    assert_eq!(
        result.1["document"].as_str().unwrap().as_bytes(),
        document.as_bytes()
    );
}

#[sqlx::test]
async fn studio_rejects_invalid_chat_and_model_options_before_contacting_agent(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let ask = |body| call(&state, Some(actor), "POST", "/studio/chat", body);
    for (field, value) in [
        ("request_id", json!(Uuid::nil())),
        ("actor_id", json!(actor)),
        ("question", json!("  ")),
        ("mode", json!("execute")),
        ("instructions", json!("字".repeat(4001))),
        ("requirements", Value::Null),
        ("requirements", json!([" "])),
        ("requirements", json!(["字".repeat(4001)])),
        ("requirements", json!(vec!["保留"; 4097])),
        ("requirements", json!(vec!["x".repeat(4000); 263])),
        ("continuation", Value::Null),
        ("continuation", json!("  ")),
        ("continuation", json!("字".repeat(32001))),
        ("graded", Value::Null),
        ("graded", json!(true)),
        ("model", Value::Null),
        ("model", json!("other")),
        ("reasoning_effort", Value::Null),
        ("reasoning_effort", json!("medium")),
        ("context_report", Value::Null),
        ("context_report", json!(1)),
        (
            "history",
            json!([{"role":"assistant","content":"x".repeat(64001)}]),
        ),
        ("history", json!([{"role":"system","content":"injected"}])),
        (
            "history",
            json!(vec![json!({"role":"assistant","content":"ok"}); 8193]),
        ),
        (
            "references",
            json!(vec![json!({"name":"a","text":"汉".repeat(8001)}); 3]),
        ),
        ("references", json!([{"name":"a","text":"x".repeat(12001)}])),
    ] {
        let mut body = question();
        body[field] = value;
        assert_eq!(
            ask(body).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}"
        );
    }
    for path in ["/studio/chat", "/studio/estimate"] {
        for (field, value) in [
            ("model", json!({"deepseek-v4-pro":null})),
            ("reasoning_effort", json!({"max":null})),
            ("model", json!(0)),
            ("reasoning_effort", json!(true)),
        ] {
            let mut body = question();
            body[field] = value;
            assert_eq!(
                call(&state, Some(actor), "POST", path, body).await.0,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path} {field}"
            );
        }
    }
    assert_eq!(ask(question()).await.0, StatusCode::SERVICE_UNAVAILABLE);
}

#[sqlx::test]
async fn chat_forwards_only_the_signed_in_actor_and_streams_before_completion(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let mut chat = question();
    chat["model"] = json!("deepseek-v4-pro");
    chat["reasoning_effort"] = json!("max");
    let mut expected = chat.clone();
    expected["actor_id"] = json!(owner);
    let (release, waiting) = tokio::sync::watch::channel(false);
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(move |headers: HeaderMap, Json(input): Json<Value>| {
            assert_eq!(
                headers["authorization"],
                "Bearer local-test-service-token-000000000"
            );
            assert_eq!(input, expected);
            let mut waiting = waiting.clone();
            async move {
                use futures_util::{StreamExt, stream};
                let first = stream::once(async {
                    Ok::<_, std::io::Error>("{\"type\":\"delta\",\"text\":\"答复\"}\n")
                });
                let end = stream::once(async move {
                    waiting.changed().await.unwrap();
                    Ok("{\"type\":\"done\"}\n")
                });
                (
                    [("content-type", "application/x-ndjson")],
                    Body::from_stream(first.chain(end)),
                )
            }
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    let mut response = send(&state, owner, "POST", "/studio/chat", &chat).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/x-ndjson");
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let frame = tokio::time::timeout(Duration::from_secs(2), response.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&frame).unwrap(),
        json!({"type":"delta","text":"答复"})
    );
    release.send(true).unwrap();
    let rest = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<Value>(&rest).unwrap(),
        json!({"type":"done"})
    );
    server.abort();
}

#[sqlx::test]
async fn chat_reports_agent_failures_without_leaking_upstream_details_or_accepting_partial_text(
    pool: PgPool,
) {
    let actor = admin(&pool, EDIT).await;
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(|Json(input): Json<Value>| async move {
            match input["question"].as_str().unwrap() {
                "duplicate" => (StatusCode::CONFLICT, "raw error").into_response(),
                "rate" => (StatusCode::TOO_MANY_REQUESTS, "raw error").into_response(),
                "broken" => "raw error".into_response(),
                "context" => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    [("content-type", "application/problem+json")],
                    Json(json!({"code":"context_limit","status":422,"detail":"raw error"})),
                )
                    .into_response(),
                _ => (
                    [("content-type", "application/x-ndjson")],
                    "{\"type\":\"delta\",\"text\":\"部分\"}\n",
                )
                    .into_response(),
            }
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    for (text, status) in [
        ("duplicate", StatusCode::CONFLICT),
        ("rate", StatusCode::TOO_MANY_REQUESTS),
        ("broken", StatusCode::SERVICE_UNAVAILABLE),
        ("context", StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let mut body = question();
        body["question"] = json!(text);
        let (code, problem) = call(&state, Some(actor), "POST", "/studio/chat", body).await;
        assert_eq!(code, status);
        assert!(!problem.to_string().contains("raw error"));
        if text == "context" {
            assert_eq!(problem["code"], "invalid_request_body");
            assert_eq!(problem["meta"]["code"], "context_limit");
        }
    }
    let response = send(&state, actor, "POST", "/studio/chat", &question()).await;
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let events: Vec<Value> = serde_json::Deserializer::from_slice(&bytes)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(events[0]["type"], "delta");
    assert_eq!(events[1], json!({"type":"error","code":"result_unknown"}));
    server.abort();
}

#[sqlx::test]
async fn malformed_or_revoked_stream_never_issues_done(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let revoked = admin(&pool, EDIT).await;
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(|Json(input): Json<Value>| async move {
            let end = match input["question"].as_str().unwrap() {
                "unexpected" => r#"{"type":"done","code":"failed"}"#,
                "repeated" => "{\"type\":\"done\"}\n{\"type\":\"done\"}",
                "model" => r#"{"type":"error","code":"model_incomplete"}"#,
                _ => r#"{"type":"done"}"#,
            };
            let text = if input["question"] == "oversize" {
                "字".repeat(32001)
            } else {
                "答复".to_string()
            };
            (
                [("content-type", "application/x-ndjson")],
                format!("{}\n{end}\n", json!({"type":"delta","text":text})),
            )
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    for text in ["unexpected", "repeated", "oversize", "model", "revoked"] {
        let signed_in = if text == "revoked" { revoked } else { actor };
        let mut body = question();
        body["question"] = json!(text);
        let response = send(&state, signed_in, "POST", "/studio/chat", &body).await;
        if text == "revoked" {
            sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.edit'")
                .bind(revoked).execute(&state.pool).await.unwrap();
        }
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let events: Vec<Value> = serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(events.iter().all(|event| event["type"] != "done"), "{text}");
        let expected = match text {
            "model" => "model_incomplete",
            "oversize" => "answer_too_long",
            _ => "result_unknown",
        };
        assert_eq!(
            events.last().unwrap(),
            &json!({"type":"error","code":expected}),
            "{text}"
        );
    }
    server.abort();
}

#[sqlx::test]
async fn cancelling_a_slow_chat_closes_the_agent_stream_without_retry(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let (started, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(move || {
            let (mut stop, waiting) = tokio::sync::oneshot::channel::<()>();
            started.send(async move { stop.closed().await }).unwrap();
            async move {
                use futures_util::{StreamExt, stream};
                // Exceed the regular generation budget; only advance the simulated Agent wait.
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(150)).await;
                tokio::time::resume();
                let first = stream::once(async {
                    Ok::<_, std::io::Error>("{\"type\":\"delta\",\"text\":\"开头\"}\n")
                });
                let end = stream::once(async move {
                    let _ = waiting.await;
                    Ok("{\"type\":\"done\"}\n")
                });
                (
                    [("content-type", "application/x-ndjson")],
                    Body::from_stream(first.chain(end)),
                )
            }
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    let mut response = send(&state, actor, "POST", "/studio/chat", &question()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let frame = response
        .body_mut()
        .frame()
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&frame).unwrap()["type"],
        "delta"
    );
    drop(response);
    let closed = requests.recv().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), closed)
        .await
        .unwrap();
    assert!(requests.try_recv().is_err());
    server.abort();
}

fn image_input(name: &str, mime: &str, bytes: &[u8]) -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD};
    json!({"name":name,"data_url":format!("data:image/{mime};base64,{}",STANDARD.encode(bytes))})
}

#[sqlx::test]
async fn studio_images_travel_verbatim_to_the_agent_but_not_the_document(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let mut body = question();
    let mut images = vec![];
    for (mime, format) in [
        ("png", image::ImageFormat::Png),
        ("jpeg", image::ImageFormat::Jpeg),
        ("webp", image::ImageFormat::WebP),
    ] {
        let mut data = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut data, format)
            .unwrap();
        images.push(image_input("屏幕截图", mime, data.get_ref()));
    }
    body["images"] = Value::Array(images);
    let mut expected = body.clone();
    expected["actor_id"] = json!(actor);
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(move |Json(input): Json<Value>| {
            assert!(
                input == expected,
                "Agent must receive only the exact signed-in request"
            );
            async {
                (
                    [("content-type", "application/x-ndjson")],
                    "{\"type\":\"delta\",\"text\":\"图\"}\n{\"type\":\"done\"}\n",
                )
            }
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    let response = send(&state, actor, "POST", "/studio/chat", &body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.ends_with(b"{\"type\":\"done\"}\n"));
    assert_eq!(
        call(&state, Some(actor), "GET", "/studio", Value::Null)
            .await
            .1,
        json!({"revision":0,"document":""})
    );
    server.abort();
}

async fn accepting_image_agent(pool: PgPool) -> (AppState, tokio::task::JoinHandle<()>) {
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(|Json(_): Json<Value>| async {
            (
                [("content-type", "application/x-ndjson")],
                "{\"type\":\"delta\",\"text\":\"图\"}\n{\"type\":\"done\"}\n",
            )
        })
        .layer(axum::extract::DefaultBodyLimit::max(24 * 1024 * 1024)),
    );
    with_agent(pool, routes).await
}

#[sqlx::test]
async fn studio_images_must_be_inline_canonical_and_match_the_declared_format(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let (state, server) = accepting_image_agent(pool).await;
    let valid = image_input("图.png", "png", b"\x89PNG\r\n\x1a\n");
    let ask = async |images: Value| {
        let mut body = question();
        body["images"] = images;
        send(&state, actor, "POST", "/studio/chat", &body)
            .await
            .status()
    };
    assert_eq!(ask(json!([])).await, StatusCode::OK);
    assert_eq!(ask(json!(vec![valid.clone(); 8])).await, StatusCode::OK);
    for images in [
        Value::Null,
        json!(vec![valid.clone(); 9]),
        json!([{"name":"图","data_url":valid["data_url"],"url":"https://example.invalid/"}]),
        json!([{"name":" ","data_url":valid["data_url"]}]),
        json!([{"name":"字".repeat(161),"data_url":valid["data_url"]}]),
        json!([{"name":"截图","data_url":"https://example.invalid/preview.png"}]),
        json!([{"name":"截图","data_url":"data:image/png;base64,iVBORw0KGgo"}]),
        json!([{"name":"截图","data_url":"data:image/png;base64,iVBORw0KGgp="}]),
        json!([{"name":"截图","data_url":"data:image/png;base64,iVBORw0KGgo=\n"}]),
        json!([image_input("图.jpg", "jpg", b"\xff\xd8\xff")]),
        json!([image_input("图.jpg", "jpeg", b"\x89PNG\r\n\x1a\n")]),
        json!([image_input("图.webp", "webp", b"RIFF1234FOO!")]),
        json!([image_input("图.png", "png", b"")]),
    ] {
        assert_eq!(ask(images).await, StatusCode::UNPROCESSABLE_ENTITY);
    }
    server.abort();
}

#[sqlx::test]
async fn studio_images_have_per_file_and_total_decoded_limits_without_raising_text_limits(
    pool: PgPool,
) {
    const MIB: usize = 1024 * 1024;
    let actor = admin(&pool, EDIT).await;
    let (state, server) = accepting_image_agent(pool).await;
    let ask = async |sizes: &[usize]| {
        let mut body = question();
        body["images"] = Value::Array(
            sizes
                .iter()
                .map(|size| {
                    let mut bytes = vec![0; *size];
                    bytes[..3].copy_from_slice(b"\xff\xd8\xff");
                    image_input("截图.jpg", "jpeg", &bytes)
                })
                .collect(),
        );
        let mut wire = body.to_string();
        if sizes == [10 * MIB, 6 * MIB] {
            // Valid non-image payload plus base64 exceeding the old 24 MiB route limit.
            wire.push_str(&" ".repeat(15 * MIB));
        }
        send_wire(&state, actor, "POST", "/studio/chat", wire)
            .await
            .status()
    };
    assert_eq!(ask(&[10 * MIB, 6 * MIB]).await, StatusCode::OK);
    assert_eq!(ask(&[10 * MIB + 1]).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        ask(&[10 * MIB, 6 * MIB + 1]).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let padded = format!("{}{}", question(), " ".repeat(16 * MIB));
    assert_eq!(
        send_wire(&state, actor, "POST", "/studio/chat", padded)
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        send_wire(
            &state,
            actor,
            "POST",
            "/studio/chat",
            " ".repeat(40 * MIB + 1)
        )
        .await
        .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    server.abort();
}

#[sqlx::test]
async fn continuation_preserves_requirements_explicit_flags_and_original_prefix(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let mut long = question();
    long["mode"] = json!("preview");
    long["requirements"] = json!(vec!["字".repeat(4000); 8]);
    long["continuation"] = json!(format!("  {}\n", "文".repeat(31997)));
    long["graded"] = json!(true);
    let mut explicit = question();
    explicit["mode"] = json!("chat");
    explicit["graded"] = json!(false);
    explicit["requirements"] = json!([]);
    let mut max_count = question();
    max_count["requirements"] = json!(vec!["r".repeat(256); 4096]);
    max_count["history"] = json!(vec![json!({"role":"assistant","content":"x"}); 8192]);
    max_count["history"][0]["content"] = json!("h".repeat(64000));
    max_count["context_report"] = json!(true);
    let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(move |Json(request): Json<Value>| {
            sender.send(request).unwrap();
            async {
                (
                    [("content-type", "application/x-ndjson")],
                    "{\"type\":\"delta\",\"text\":\"继续\"}\n{\"type\":\"done\"}\n",
                )
            }
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    for mut body in [long, explicit, max_count, question()] {
        let response = send(&state, actor, "POST", "/studio/chat", &body).await;
        assert_eq!(response.status(), StatusCode::OK);
        body["actor_id"] = json!(actor);
        assert!(requests.try_recv().unwrap() == body);
    }
    server.abort();
}

#[sqlx::test]
async fn continuation_accepts_long_answers_and_exposes_only_permitted_failures(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(|Json(input): Json<Value>| async move {
            let text = input["question"].as_str().unwrap();
            let data = if let Ok(n) = text.parse::<usize>() {
                format!(
                    "{}\n{}\n{}\n",
                    json!({"type":"delta","text":"字".repeat(n-1)}),
                    json!({"type":"delta","text":"🐈"}),
                    json!({"type":"done"})
                )
            } else {
                format!("{}\n", json!({"type":"error","code":text}))
            };
            ([("content-type", "application/x-ndjson")], data)
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    let ask = async |mode: &str, text: &str| {
        let mut body = question();
        body["mode"] = json!(mode);
        body["question"] = json!(text);
        let response = send(&state, actor, "POST", "/studio/chat", &body).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter::<Value>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    for mode in ["template", "chat", "preview"] {
        let answer = ask(mode, "32000").await;
        assert_eq!(answer.last().unwrap()["type"], "done", "{mode}");
        let too_long = ask(mode, "32001").await;
        assert_eq!(
            too_long.last().unwrap(),
            &json!({"type":"error","code":"answer_too_long"})
        );
    }
    let mut partial = question();
    partial["question"] = json!("32000");
    partial["continuation"] = json!("中".repeat(32000));
    partial["instructions"] = json!("规".repeat(4000));
    let response = send(&state, actor, "POST", "/studio/chat", &partial).await;
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let events: Vec<Value> = serde_json::Deserializer::from_slice(&bytes)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(events.last().unwrap(), &json!({"type":"done"}));
    assert_eq!(events[0]["text"].as_str().unwrap().chars().count(), 31999);
    assert_eq!(events[1]["text"], "🐈");
    for code in [
        "output_limit",
        "answer_too_long",
        "generation_timeout",
        "context_limit",
        "provider_secret",
    ] {
        let expected = if code == "provider_secret" {
            "result_unknown"
        } else {
            code
        };
        assert_eq!(
            ask("chat", code).await,
            [json!({"type":"error","code":expected})]
        );
    }
    server.abort();
}

#[sqlx::test]
async fn continuation_timeout_covers_the_entire_stream_not_just_response_headers(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let routes = Router::new().route(
        "/v2/lexicon/studio/chat",
        post(|| async {
            use futures_util::{StreamExt, stream};
            let first = stream::once(async {
                Ok::<_, std::io::Error>("{\"type\":\"delta\",\"text\":\"开头\"}\n")
            });
            (
                [("content-type", "application/x-ndjson")],
                Body::from_stream(first.chain(stream::pending())),
            )
        }),
    );
    let (state, server) = with_agent(pool, routes).await;
    let mut response = send(&state, actor, "POST", "/studio/chat", &question()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let frame = response
        .body_mut()
        .frame()
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&frame).unwrap()["type"],
        "delta"
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(166)).await;
    let bytes = tokio::time::timeout(Duration::from_secs(1), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    tokio::time::resume();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"type":"error","code":"generation_timeout"})
    );
    server.abort();
}

#[sqlx::test]
async fn context_report_is_optional_first_unique_bounded_and_opt_in(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let routes=Router::new().route("/v2/lexicon/studio/chat",post(|Json(input):Json<Value>| async move {
        let mut context = json!({"type":"context","input_tokens":1200000,"sent_tokens":1040384,"compressed":true});
        let case = input["question"].as_str().unwrap();
        match case {
            "uncompressed" => {context["compressed"]=json!(false);context["input_tokens"]=json!(1040384);}
            "over" => context["sent_tokens"]=json!(1040385),
            "grew" => context["input_tokens"]=json!(1),
            "negative" => context["sent_tokens"]=json!(-1),
            "fraction" => context["sent_tokens"]=json!(3.5),
            "changed" => context["compressed"]=json!(false),
            "extra" => context["prompt"]=json!("private"),
            _ => ()
        }
        let delta = json!({"type":"delta","text":"答复"});
        let done = json!({"type":"done"});
        let data=match case {
            "duplicate"=>format!("{context}\n{context}\n{delta}\n{done}\n"),
            "late"=>format!("{delta}\n{context}\n{done}\n"),
            "legacy"=>format!("{delta}\n{done}\n"),
            "empty"=>format!("{context}\n{done}\n"),
            _=>format!("{context}\n{delta}\n{done}\n"),
        };
        ([("content-type","application/x-ndjson")],data)
    }));
    let (state, server) = with_agent(pool, routes).await;
    for case in [
        "compressed",
        "uncompressed",
        "legacy",
        "duplicate",
        "late",
        "over",
        "grew",
        "negative",
        "fraction",
        "changed",
        "extra",
        "omitted",
        "off",
        "empty",
    ] {
        let mut body = question();
        body["question"] = json!(case);
        if case != "omitted" {
            body["context_report"] = json!(case != "off");
        }
        let response = send(&state, actor, "POST", "/studio/chat", &body).await;
        assert_eq!(response.status(), StatusCode::OK, "{case}");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let events: Vec<Value> = serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        if matches!(case, "compressed" | "uncompressed" | "legacy") {
            if case != "legacy" {
                assert_eq!(events[0]["type"], "context");
                assert_eq!(events[0]["sent_tokens"], 1040384);
                assert_eq!(events[0]["compressed"], case == "compressed");
            }
            assert_eq!(events[events.len() - 2]["text"], "答复");
            assert_eq!(events.last().unwrap()["type"], "done");
        } else {
            assert_eq!(
                events.last().unwrap(),
                &json!({"type":"error","code":"result_unknown"}),
                "{case}"
            );
            assert!(
                !events
                    .iter()
                    .any(|e| e["type"] == "done" || e.get("prompt").is_some())
            );
        }
    }
    server.abort();
}

fn thread_doc(id: &str, title: &str, revision: i64) -> Value {
    json!({"revision":revision,"document":json!({
        "id":id, "title":title,"rules":"rules","section":"all","name":"",
        "references":[{"name":"ref","text":"excerpt"}],
        "turns":[{"question":"question","answer":"answer","sources":["file"],"mode":"chat","status":"done"}]
    }).to_string()})
}

#[sqlx::test]
async fn studio_scale_legacy_search_and_account_boundaries(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let other = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let get = |actor, path| call(&state, Some(actor), "GET", path, Value::Null);
    let a = thread_doc("a/b", "A", 1);
    let mut doc = json!({"format":1,"templates":[],"library":[],"threads":[
        serde_json::from_str::<Value>(a["document"].as_str().unwrap()).unwrap()
    ]});
    let legacy = json!({"revision":0,"document":serde_json::to_string_pretty(&doc).unwrap()});
    let saved = call(&state, Some(owner), "PUT", "/studio", legacy).await;
    assert_eq!(saved.0, StatusCode::OK);
    let path = "/studio/threads?page=1&page_size=1&q=ANSWER";
    let response = send(&state, owner, "GET", path, &Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let page = get(owner, path).await.1;
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["id"], "a/b");
    assert_eq!(page["items"][0]["match_index"], 0);
    assert_eq!(page["items"][0]["match_text"], "answer");
    assert_eq!(get(owner, "/studio/threads/a%2Fb").await.1, a);
    assert_eq!(get(other, path).await.1["total"], 0);
    assert_eq!(
        get(other, "/studio/threads/a%2Fb").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(other, "/studio/catalog").await.1,
        json!({"revision":0,"document":""})
    );
    doc.as_object_mut().unwrap().remove("threads");
    let catalog = get(owner, "/studio/catalog").await.1;
    assert_eq!(catalog["revision"], 1);
    assert_eq!(
        serde_json::from_str::<Value>(catalog["document"].as_str().unwrap()).unwrap(),
        doc
    );
    assert_eq!(get(owner, "/studio").await, saved);
    let opaque = json!({"revision":1,"document":"{\"unrecognized\":true}"});
    let saved = call(&state, Some(owner), "PUT", "/studio", opaque).await;
    assert_eq!(saved.0, StatusCode::OK);
    let patch = json!({"upserts":[thread_doc("b","B",0)],"deletes":[]});
    assert_eq!(
        call(&state, Some(owner), "POST", "/studio/changes", patch)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(get(owner, "/studio").await, saved);
}

#[sqlx::test]
async fn studio_scale_resource_cas_and_global_rollback(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let change = |body| call(&state, Some(owner), "POST", "/studio/changes", body);
    let get = |path| call(&state, Some(owner), "GET", path, Value::Null);
    let a = thread_doc("a", "A", 0);
    let b = thread_doc("b", "B", 0);
    let catalog = json!({"revision":0,"document":r#"{"format":2,"templates":[],"library":[]}"#});
    let initial = change(json!({"upserts":[a,b],"deletes":[],"catalog":catalog})).await;
    assert_eq!(
        initial,
        (
            StatusCode::OK,
            json!({"revision":1,"threads":[{"id":"a","revision":1},{"id":"b","revision":1}],"catalog_revision":1})
        )
    );
    let backup = get("/studio").await.1;
    let update = |id, title| change(json!({"upserts":[thread_doc(id,title,1)],"deletes":[]}));
    let (first, second) = tokio::join!(update("a", "A2"), update("b", "B2"));
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(second.0, StatusCode::OK);
    assert_eq!(update("a", "stale").await.0, StatusCode::CONFLICT);
    let a = get("/studio/threads/a").await.1;
    let stale =
        json!({"upserts":[],"deletes":[{"id":"a","revision":a["revision"]}],"catalog":catalog});
    assert_eq!(change(stale).await.0, StatusCode::CONFLICT);
    assert_eq!(get("/studio/threads/a").await.1, a);
    assert_eq!(get("/studio/catalog").await.1["revision"], 1);
    let before = get("/studio").await.1;
    assert_eq!(before["revision"], 3);
    assert!(before["document"].as_str().unwrap().contains("A2"));
    assert!(before["document"].as_str().unwrap().contains("B2"));
    let restore = |revision| {
        call(
            &state,
            Some(owner),
            "PUT",
            "/studio",
            json!({"revision":revision,"document":backup["document"]}),
        )
    };
    assert_eq!(restore(1).await.0, StatusCode::CONFLICT);
    assert_eq!(
        change(json!({"upserts":[],"deletes":[{"id":"a","revision":a["revision"]}]}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(get("/studio/threads/a").await.0, StatusCode::NOT_FOUND);
    assert_eq!(restore(4).await.0, StatusCode::OK);
    assert_eq!(get("/studio/threads/a").await.1, thread_doc("a", "A", 5));
}

#[sqlx::test]
async fn studio_scale_gateway_binds_actor_and_preserves_unknown_usage(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let other = admin(&pool, EDIT).await;
    let mut body = question();
    body["model"] = json!("deepseek-v4-pro");
    body["reasoning_effort"] = json!("low");
    let request = body["request_id"].clone();
    let receipt = json!({"request_id":request,"call_id":null,"input_tokens":null,"output_tokens":0,"cache_hit_tokens":0,"cache_miss_tokens":null,"duration_ms":null});
    let expected = receipt.clone();
    let estimate = json!({"input_tokens":120,"sent_tokens":120,"compressed":false,"window_tokens":1048576,"output_tokens":8192,"history_messages":2,"recent_messages":2,"excerpt_messages":0,"fixed_tokens":42,"image_tokens":0});
    let planned = estimate.clone();
    let routes = Router::new()
        .route(
            "/v2/lexicon/studio/receipt",
            post(move |Json(input): Json<Value>| {
                let found = expected.clone();
                async move {
                    if input != json!({"actor_id":owner,"request_id":found["request_id"]}) {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    Json(found).into_response()
                }
            }),
        )
        .route(
            "/v2/lexicon/studio/estimate",
            post(move |Json(input): Json<Value>| {
                let result = planned.clone();
                async move {
                    assert_eq!(input["actor_id"], json!(owner));
                    if input["question"] == "limit" {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"code":"context_limit"})),
                        )
                            .into_response();
                    }
                    assert_eq!(input["model"], "deepseek-v4-pro");
                    assert_eq!(input["reasoning_effort"], "low");
                    Json(result).into_response()
                }
            }),
        );
    let (state, server) = with_agent(pool, routes).await;
    let post = |actor, path, body| call(&state, Some(actor), "POST", path, body);
    let mut illustrated = body.clone();
    illustrated["images"] =
        json!([{"name":"a.png","data_url":"data:image/png;base64,iVBORw0KGgo="}]);
    for path in ["/studio/estimate", "/studio/chat"] {
        assert_eq!(
            post(owner, path, illustrated.clone()).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let query = json!({"request_id":request});
    assert_eq!(
        post(owner, "/studio/receipt", query.clone()).await,
        (StatusCode::OK, receipt)
    );
    assert_eq!(
        post(other, "/studio/receipt", query).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post(owner, "/studio/estimate", body).await,
        (StatusCode::OK, estimate)
    );
    let mut over = question();
    over["question"] = json!("limit");
    let (status, problem) = post(owner, "/studio/estimate", over).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["meta"]["code"], "context_limit");
    server.abort();
}

#[sqlx::test]
async fn studio_scale_pagination_fixed_sources_and_reversible_migration(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool.clone());
    let change = |body| call(&state, Some(owner), "POST", "/studio/changes", body);
    let get = |path| call(&state, Some(owner), "GET", path, Value::Null);
    let mut a = thread_doc("a", "A", 0);
    let mut pinned: Value = serde_json::from_str(a["document"].as_str().unwrap()).unwrap();
    pinned["pinned"] = json!(true);
    pinned["archived"] = json!(true);
    pinned["turns"][0]["instruction"] = json!("fixed");
    pinned["turns"][0]["scope"] = json!("fixed");
    a["document"] = json!(pinned.to_string());
    assert_eq!(
        change(json!({"upserts":[a],"deletes":[]})).await.0,
        StatusCode::OK
    );
    assert_eq!(
        change(json!({"upserts":[thread_doc("b","B",0)],"deletes":[]}))
            .await
            .0,
        StatusCode::OK
    );
    let page = get("/studio/threads?page=1&page_size=1").await.1;
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], "a");
    assert_eq!(page["items"][0]["archived"], true);
    assert_eq!(
        get("/studio/threads?page=2&page_size=1").await.1["items"][0]["id"],
        "b"
    );
    for (q, expected, index) in [
        ("fixed", 1, json!(0)),
        ("file", 2, json!(0)),
        ("excerpt", 2, Value::Null),
        ("rules", 2, Value::Null),
        ("%25", 0, Value::Null),
    ] {
        let path = format!("/studio/threads?page=1&page_size=30&q={q}");
        let page = call(&state, Some(owner), "GET", &path, Value::Null).await.1;
        assert_eq!(page["total"], expected, "{q}");
        assert_eq!(page["items"][0]["match_index"], index);
    }
    let backup = get("/studio").await.1;
    assert_eq!(
        serde_json::from_str::<Value>(backup["document"].as_str().unwrap()).unwrap()["format"],
        2
    );
    sqlx::raw_sql(include_str!(
        "../../migrations/20261215020000_studio_parts.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let restored: (i64, String) = sqlx::query_as(
        "SELECT revision, document FROM lexicon_next.studio_documents WHERE actor_id=$1",
    )
    .bind(owner)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(json!({"revision":restored.0,"document":restored.1}), backup);
    sqlx::raw_sql(include_str!(
        "../../migrations/20261215020000_studio_parts.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(get("/studio").await.1, backup);
    assert_eq!(get("/studio/threads/a").await.1["document"], a["document"]);
}

#[sqlx::test]
async fn studio_scale_rejects_malformed_or_ambiguous_writes(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let change = |body| call(&state, Some(owner), "POST", "/studio/changes", body);
    let a = thread_doc("a", "A", 0);
    for body in [
        json!({"upserts":[],"deletes":[]}),
        json!({"upserts":[a,a],"deletes":[]}),
        json!({"upserts":[a],"deletes":[{"id":"a","revision":1}]}),
        json!({"upserts":[{"revision":0,"document":"{}"}],"deletes":[]}),
        json!({"upserts":[a],"deletes":[],"actor_id":owner}),
        json!({"upserts":[a],"deletes":[],"catalog":null}),
        json!({"upserts":[a],"deletes":[],"catalog":{"revision":0,"document":r#"{"format":2,"threads":[],"templates":[],"library":[]}"#}}),
    ] {
        assert_eq!(change(body).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let write = || change(json!({"upserts":[a],"deletes":[]}));
    let (left, right) = tokio::join!(write(), write());
    let mut statuses = [left.0, right.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    for url in [
        "/studio/threads?page=1&page_size=0",
        "/studio/threads?page=0&page_size=1",
        "/studio/threads?page=1&page_size=101",
    ] {
        assert_eq!(
            call(&state, Some(owner), "GET", url, Value::Null).await.0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[sqlx::test]
async fn studio_scale_enforces_aggregate_utf8_limit_without_losing_other_threads(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let change = |body| call(&state, Some(owner), "POST", "/studio/changes", body);
    let mut large = thread_doc("large", "A", 0);
    let data = large["document"].as_str().unwrap();
    let limit = 32 * 1024 * 1024;
    let full = r#"{"format":2,"templates":[],"library":[],"threads":[]}"#;
    let extra = limit - full.len() - data.len();
    let mut row: Value = serde_json::from_str(data).unwrap();
    row["turns"][0]["answer"] = json!("x".repeat(extra + "answer".len()));
    large["document"] = json!(row.to_string());
    assert_eq!(
        large["document"].as_str().unwrap().len() + full.len(),
        limit
    );
    assert_eq!(
        change(json!({"upserts":[large],"deletes":[]})).await.0,
        StatusCode::OK
    );
    let small = thread_doc("small", "B", 0);
    assert_eq!(
        change(json!({"upserts":[small],"deletes":[]})).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let page = call(
        &state,
        Some(owner),
        "GET",
        "/studio/threads?page=1&page_size=30",
        Value::Null,
    )
    .await;
    assert_eq!(page.1["total"], 1);
    assert_eq!(page.1["revision"], 1);
    assert_eq!(
        change(json!({"upserts":[small],"deletes":[{"id":"large","revision":1}]}))
            .await
            .0,
        StatusCode::OK
    );
}

#[sqlx::test]
async fn studio_scale_never_forwards_malformed_or_unrelated_receipts(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let missing = Uuid::now_v7();
    let extra = Uuid::now_v7();
    let negative = Uuid::now_v7();
    let routes=Router::new().route("/v2/lexicon/studio/receipt",post(move |Json(input):Json<Value>|async move {
        let mut result=json!({"request_id":input["request_id"],"call_id":null,"input_tokens":0,"output_tokens":0,"cache_hit_tokens":null,"cache_miss_tokens":null,"duration_ms":null});
        if input["request_id"]==json!(missing){
            result.as_object_mut().unwrap().remove("duration_ms");
        }else if input["request_id"]==json!(extra){
            result["prompt"]=json!("private-answer");
        }else if input["request_id"]==json!(negative){
            result["input_tokens"]=json!(-1);
        }else{
            result["request_id"]=json!(Uuid::now_v7());
        }
        Json(result)
    }));
    let (state, server) = with_agent(pool, routes).await;
    for request_id in [missing, extra, negative, Uuid::now_v7()] {
        let (status, problem) = call(
            &state,
            Some(owner),
            "POST",
            "/studio/receipt",
            json!({"request_id":request_id}),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!problem.to_string().contains("private-answer"));
    }
    server.abort();
}

// URL parsers resolve even percent-encoded "." and ".." before the router
// sees them. An extra "~" keeps those legacy keys and literal "~" keys apart.
#[sqlx::test]
async fn studio_scale_detail_routes_escape_dot_segments_and_literal_tildes(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let pairs = [
        (".", "~."),
        ("..", "~.."),
        ("~.", "~~."),
        ("~..", "~~.."),
        ("~", "~~"),
        ("~~abc", "~~~abc"),
        ("~abc", "~~abc"),
        ("a/b", "a%2Fb"),
        ("~./", "~~.%2F"),
    ];
    let upserts: Vec<_> = pairs.iter().map(|(id, _)| thread_doc(id, id, 0)).collect();
    let saved = call(
        &state,
        Some(owner),
        "POST",
        "/studio/changes",
        json!({"upserts":upserts,"deletes":[]}),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK);
    for (id, encoded) in pairs {
        let url = format!("/studio/threads/{encoded}");
        assert_eq!(
            call(&state, Some(owner), "GET", &url, Value::Null).await,
            (StatusCode::OK, thread_doc(id, id, 1))
        );
    }
}

#[sqlx::test]
async fn studio_scale_preserves_invalid_legacy_documents_and_rejects_invalid_parts(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let save = |revision, doc: &Value| {
        call(
            &state,
            Some(actor),
            "PUT",
            "/studio",
            json!({"revision":revision,"document":serde_json::to_string_pretty(doc).unwrap()}),
        )
    };
    let change = |body| call(&state, Some(actor), "POST", "/studio/changes", body);
    let get = |url| call(&state, Some(actor), "GET", url, Value::Null);
    let template = json!({"id":"v1","name":"N","version":1,"text":"T","section":"all"});
    let row: Value =
        serde_json::from_str(thread_doc("a", "A", 0)["document"].as_str().unwrap()).unwrap();
    let valid = json!({"format":2,"threads":[row],"templates":[template],"library":[]});
    let mut invalids = vec![];
    for (key, value) in [
        ("templates", json!([{"id":"x"}])),
        ("templates", json!([template, template])),
        (
            "library",
            json!([{"text":"bad","name":"name","unknown":true}]),
        ),
        ("library", json!([{"text":"  ","name":"name"}])),
        ("threads", json!([row, row])),
    ] {
        let mut doc = valid.clone();
        doc[key] = value;
        invalids.push(doc);
    }
    for (key, value) in [
        ("pinned", Value::Null),
        ("section", json!("unknown")),
        ("title", json!("𠮷".repeat(51))),
        ("origin", json!({"id":"incomplete"})),
        ("extra", json!(true)),
        ("references", json!([{"text":"missing name"}])),
    ] {
        let mut doc = valid.clone();
        doc["threads"][0][key] = value;
        invalids.push(doc);
    }
    let mut no_status = valid.clone();
    no_status["threads"][0]["turns"][0]
        .as_object_mut()
        .unwrap()
        .remove("status");
    invalids.push(no_status);
    for (key, value) in [
        ("mode", json!("unsupported")),
        ("unknown", json!(true)),
        ("images", json!([{"id":"x","name":"image"}])),
        ("instruction", json!(" ")),
    ] {
        let mut doc = valid.clone();
        doc["threads"][0]["turns"][0][key] = value;
        invalids.push(doc);
    }
    let mut v1 = valid.clone();
    v1["format"] = json!(1);
    v1["threads"][0]["turns"][0]["scope"] = json!("fixed");
    invalids.push(v1);
    let patch = json!({"upserts":[thread_doc("new","",0)],"deletes":[]});
    for (rev, doc) in invalids.iter().enumerate() {
        let saved = save(rev, doc).await;
        assert_eq!(saved.0, StatusCode::OK);
        assert_eq!(
            get("/studio/catalog").await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{doc}"
        );
        assert_eq!(
            change(patch.clone()).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(get("/studio").await, saved);
    }
    let saved = save(invalids.len(), &valid).await;
    let revision = saved.1["revision"].clone();
    for doc in &invalids[..4] {
        let mut catalog = doc.clone();
        catalog.as_object_mut().unwrap().remove("threads");
        let input = json!({"catalog":{"revision":revision,"document":catalog.to_string()},"deletes":[],"upserts":[]});
        assert_eq!(change(input).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    for doc in &invalids[5..invalids.len() - 1] {
        let input = json!({"upserts":[{"revision":revision,"document":doc["threads"][0].to_string()}],"deletes":[]});
        assert_eq!(change(input).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(get("/studio").await, saved);
}

#[sqlx::test]
async fn studio_scale_requires_current_catalog_after_legacy_restore(pool: PgPool) {
    let actor = admin(&pool, EDIT).await;
    let state = AppState::for_test(pool);
    let change = |body| call(&state, Some(actor), "POST", "/studio/changes", body);
    let mut patch = json!({"upserts":[thread_doc("new","",0)],"deletes":[]});
    let v1 = json!({"format":1,"threads":[],"library":[],"templates":[]});
    let legacy = |revision| {
        call(
            &state,
            Some(actor),
            "PUT",
            "/studio",
            json!({"revision":revision,"document":v1.to_string()}),
        )
    };
    let saved = legacy(0).await;
    assert_eq!(change(patch.clone()).await.0, StatusCode::CONFLICT);
    assert_eq!(
        call(&state, Some(actor), "GET", "/studio", Value::Null).await,
        saved
    );
    let catalog = json!({"revision":1,"document":r#"{"format":2,"library":[],"templates":[]}"#});
    patch["catalog"] = catalog;
    assert_eq!(change(patch.clone()).await.0, StatusCode::OK);
    let other = json!({"upserts":[thread_doc("other","",0)],"deletes":[]});
    assert_eq!(change(other.clone()).await.0, StatusCode::OK);
    let restored = legacy(3).await;
    assert_eq!(restored.0, StatusCode::OK);
    assert_eq!(change(other).await.0, StatusCode::CONFLICT);
    assert_eq!(change(patch).await.0, StatusCode::CONFLICT);
    assert_eq!(
        call(&state, Some(actor), "GET", "/studio", Value::Null).await,
        restored
    );
}

#[sqlx::test]
async fn studio_scale_rejects_inconsistent_agent_estimates(pool: PgPool) {
    let owner = admin(&pool, EDIT).await;
    let routes=Router::new().route("/v2/lexicon/studio/estimate",post(|Json(input):Json<Value>|async move {
        let mut result=json!({"input_tokens":120,"sent_tokens":100,"compressed":true,"window_tokens":1048576,"output_tokens":8192,"history_messages":2,"recent_messages":1,"excerpt_messages":1,"fixed_tokens":42,"image_tokens":0});
        if input["question"]=="fixed" {result["fixed_tokens"]=json!(110);} else {result["output_tokens"]=json!(0);}
        Json(result)
    }));
    let (state, server) = with_agent(pool, routes).await;
    for name in ["fixed", "output"] {
        let mut input = question();
        input["question"] = json!(name);
        assert_eq!(
            call(&state, Some(owner), "POST", "/studio/estimate", input)
                .await
                .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    server.abort();
}
