use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode},
    routing::get,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Mutex;
use tower::ServiceExt;
use tsz_rust::{
    admin::{AdminRepository, AdminRole, NewAdmin},
    state::AppState,
};
use uuid::Uuid;

#[sqlx::test(migrations = "./migrations")]
async fn chatgpt_accounts_login_and_model_selection_are_super_only(pool: PgPool) {
    let mut state = AppState::for_test(pool);
    let (_, token) = seed(&state, AdminRole::SuperAdmin).await;
    let (_, normal) = seed(&state, AdminRole::Admin).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let id = Uuid::now_v7();
    let count = calls.clone();
    let agent = Router::new().fallback(move |headers: HeaderMap, request: Request<Body>| {
        let count = count.clone();
        async move {
            assert_eq!(headers["authorization"], "Bearer chatgpt-test-outbound");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            count.fetch_add(1, Ordering::SeqCst);
            let result = match request.uri().path() {
                "/v1/chatgpt/setup" => json!({"login_method":"ssh"}),
                "/v1/chatgpt/accounts" | "/v1/chatgpt/account" => json!({"configured":true,"active":"oaiapp_fixture","accounts":[{"client_id":"oaiapp_fixture","email":"fixture@example.test","signed_in":true,"plan_enabled":true}],"pending_login":null}),
                "/v1/chatgpt/login" => json!({"attempt_id":id,"authorization_url":"https://auth.openai.com/api/accounts/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback","expires_at":"2026-10-29T08:00:00Z"}),
                "/v1/chatgpt/accounts/oaiapp_fixture" => json!({"remote_revoked":false}),
                "/v1/model-selection" => json!({"source":"chatgpt","provider_id":"oaiapp_fixture","model_id":"fixture-model"}),
                _ => json!({"status":"pending","expires_at":"2026-10-29T08:00:00Z","error":null}),
            };
            Json(result)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent).await.unwrap();
    });
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{address}"),
        outbound_token: "chatgpt-test-outbound".into(),
        client: reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(1))
            .build()
            .unwrap(),
    }));
    let routes = [
        (Method::GET, "/chatgpt/setup".to_owned()),
        (Method::GET, "/chatgpt".to_owned()),
        (Method::POST, "/chatgpt/login".to_owned()),
        (Method::GET, format!("/chatgpt/login/{id}")),
        (Method::DELETE, format!("/chatgpt/login/{id}")),
        (Method::PUT, "/chatgpt/account".to_owned()),
        (
            Method::DELETE,
            "/chatgpt/accounts/oaiapp_fixture".to_owned(),
        ),
        (Method::GET, "/ai-models/model".to_owned()),
        (Method::PUT, "/ai-models/model".to_owned()),
    ];
    for (method, path) in &routes {
        for (credential, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(&normal), StatusCode::FORBIDDEN),
            (Some(&token), StatusCode::OK),
        ] {
            let before = calls.load(Ordering::SeqCst);
            let body = if path == "/ai-models/model" {
                json!({"source":"chatgpt","provider_id":"oaiapp_fixture","model_id":"fixture-model"})
            } else {
                json!({"client_id":"oaiapp_fixture"})
            };
            let mut request = Request::builder()
                .method(method.clone())
                .uri(format!("/api/v1/admin{path}"))
                .header("content-type", "application/json");
            if let Some(credential) = credential {
                request = request.header("authorization", format!("Bearer {credential}"));
            }
            let response = tsz_rust::router(state.clone())
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
            if expected == StatusCode::OK {
                assert_eq!(response.headers()["cache-control"], "no-store");
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert!(
                    !value.contains("chatgpt-test-outbound")
                        && !value.contains("access_token")
                        && !value.contains("refresh_token")
                );
            } else {
                assert_eq!(calls.load(Ordering::SeqCst), before);
            }
        }
    }
    server.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn chatgpt_setup_supports_legacy_agent_and_rejects_unexpected_fields(pool: PgPool) {
    let mut state = AppState::for_test(pool);
    let (_, token) = seed(&state, AdminRole::SuperAdmin).await;
    let reply = Arc::new(Mutex::new((
        StatusCode::NOT_FOUND,
        json!({"code":"not_found"}),
    )));
    let upstream = reply.clone();
    let agent = Router::new().fallback(move || {
        let upstream = upstream.clone();
        async move {
            let (status, body) = upstream.lock().await.clone();
            (status, Json(body))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent).await.unwrap();
    });
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{address}"),
        outbound_token: "fixture-only-not-a-real-service-token".into(),
        client: reqwest::Client::new(),
    }));
    for (status, body, expected) in [
        (
            StatusCode::NOT_FOUND,
            json!({"code":"not_found"}),
            StatusCode::OK,
        ),
        (
            StatusCode::OK,
            json!({"login_method":"ssh","access_token":"private-upstream-value"}),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            StatusCode::OK,
            json!({"login_method":"unknown"}),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"detail":"private-upstream-value"}),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        *reply.lock().await = (status, body);
        let response = tsz_rust::router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/admin/chatgpt/setup")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!value.contains("private-upstream-value"));
        if expected == StatusCode::OK {
            assert_eq!(
                serde_json::from_str::<Value>(&value).unwrap(),
                json!({"login_method":"local"})
            );
        }
    }
    server.abort();
}

async fn seed(state: &AppState, role: AdminRole) -> (Uuid, String) {
    let id = Uuid::now_v7();
    AdminRepository::new(state.pool.clone())
        .create(NewAdmin {
            id,
            phone: format!("1{}", id.as_u128()),
            display_name: "模型管理测试".into(),
            password_hash: "unused-hash".into(),
            role,
            must_change_password: false,
            created_by_admin_id: None,
        })
        .await
        .unwrap();
    (
        id,
        state
            .admin_token_manager
            .generate(id, role.as_str())
            .unwrap(),
    )
}

async fn request(
    state: &AppState,
    token: Option<&str>,
    method: Method,
    suffix: &str,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("/api/v1/admin/ai-models{suffix}"));
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}

#[sqlx::test(migrations = "./migrations")]
async fn model_selection_is_forwarded_to_agent_and_reread(pool: PgPool) {
    let state = AppState::for_test(pool);
    let (_, token) = seed(&state, AdminRole::SuperAdmin).await;
    let selected = Arc::new(Mutex::new(
        json!({"source":"direct","provider_id":"deepseek","model_id":"deepseek-flash"}),
    ));
    let read = selected.clone();
    let write = selected.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/v1/model-selection",
        get(move |headers: HeaderMap| {
            let read = read.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer outbound-test");
                Json(read.lock().await.clone())
            }
        })
        .put(move |Json(body): Json<Value>| {
            let write = write.clone();
            async move {
                *write.lock().await = body.clone();
                Json(body)
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut state = state;
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{address}"),
        outbound_token: "outbound-test".into(),
        client: reqwest::Client::new(),
    }));
    let original = selected.lock().await.clone();
    assert_eq!(
        request(&state, Some(&token), Method::GET, "/model").await.2,
        original
    );
    let retired = json!({"source":"opencode","provider_id":"retired","model_id":"retired"});
    let target =
        json!({"source":"chatgpt","provider_id":"oaiapp_fixture","model_id":"fixture-model"});
    for (body, status, error, expected) in [
        (
            retired.to_string(),
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("invalid_request_body"),
            &original,
        ),
        (
            "{".to_owned(),
            StatusCode::BAD_REQUEST,
            Some("invalid_json"),
            &original,
        ),
        (target.to_string(), StatusCode::OK, None, &target),
    ] {
        let response = tsz_rust::router(state.clone())
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/v1/admin/ai-models/model")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if let Some(code) = error {
            assert_eq!(
                response.headers()["content-type"],
                "application/problem+json"
            );
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let problem: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(problem["code"], code);
            assert_eq!(problem["status"], status.as_u16());
        }
        assert_eq!(
            &request(&state, Some(&token), Method::GET, "/model").await.2,
            expected
        );
    }
    *selected.lock().await = retired;
    assert_eq!(
        request(&state, Some(&token), Method::GET, "/model").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    server.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn probes_are_super_only_and_proxy_async_reports_without_private_fields(pool: PgPool) {
    let mut state = AppState::for_test(pool);
    let (_, token) = seed(&state, AdminRole::SuperAdmin).await;
    let (_, normal) = seed(&state, AdminRole::Admin).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let report = json!({"batch_id":Uuid::now_v7(),"state":"running","started_at":"2026-10-28T15:00:00Z","finished_at":null,"models":[{
        "source":"direct","provider_id":"deepseek","model_id":"listed-but-unusable","name":"Test model","enabled":true,
        "status":"unavailable","checked_at":"2026-10-28T15:00:01Z","duration_ms":100.0,"http_status":503,"error":"request_failed","cost":null
    }]});
    let upstream_reply = Arc::new(Mutex::new(report.clone()));
    let returned = upstream_reply.clone();
    let count = calls.clone();
    let handler = move |headers: HeaderMap| {
        let returned = returned.clone();
        let count = count.clone();
        async move {
            assert_eq!(headers["authorization"], "Bearer probe-test-outbound");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            count.fetch_add(1, Ordering::SeqCst);
            Json(returned.lock().await.clone())
        }
    };
    let read = handler.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = Router::new().route(
        "/v1/model-probes",
        get(read).post(move |headers: HeaderMap| {
            let h = handler.clone();
            async move { (StatusCode::ACCEPTED, h(headers).await) }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{address}"),
        outbound_token: "probe-test-outbound".into(),
        client: reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(1))
            .build()
            .unwrap(),
    }));
    for method in [Method::GET, Method::POST] {
        assert_eq!(
            request(&state, None, method.clone(), "/probes").await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(&state, Some(&normal), method.clone(), "/probes")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            if method == Method::GET { 0 } else { 1 }
        );
        let (status, headers, body) =
            request(&state, Some(&token), method.clone(), "/probes").await;
        assert_eq!(
            status,
            if method == Method::POST {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            }
        );
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, report);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    upstream_reply.lock().await["models"][0]["api_key"] = json!("private-upstream-value");
    let (status, _, body) = request(&state, Some(&token), Method::GET, "/probes").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!body.to_string().contains("private-upstream-value"));
    server.abort();
}
