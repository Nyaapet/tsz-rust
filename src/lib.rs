pub mod account_deletion;
pub mod admin;
pub mod api;
pub mod auth;
pub mod avatar;
pub mod catalog;
mod cefr;
pub mod check_ins;
pub mod coins;
pub mod config;
pub mod constant;
pub mod dashboard;
pub mod deployment_migrations;
mod deployment_workers;
pub mod dictation_batches;
pub mod dictionary;
pub mod error;
mod follow_along;
pub mod i18n;
pub mod invitations;
mod learning_memory;
pub mod learning_tasks;
pub mod lexicon;
pub mod lexicon_next;
pub mod openapi;
pub mod otp;
pub mod platform;
mod private_practice;
pub mod question_bank;
mod recognition;
pub mod reliability;
pub mod request_id;
pub mod safe_log;
pub mod session;
pub mod speech;
pub mod startup;
pub mod state;
pub mod teacher_certification;
pub mod teacher_classes;
pub mod test_resources;
pub mod user;
pub mod wordlists;

use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    middleware,
    response::IntoResponse,
    routing::{get, post},
};
use chrono::Duration;
use config::Config;
use deadpool_redis::Pool as RedisPool;
use serde_json::json;
use sqlx::PgPool;
use tower_http::trace::TraceLayer;

use crate::{
    auth::{Realm, TokenManager},
    otp::{sender::OtpSender, service::OtpService, store::OtpStore},
    request_id::{RequestId, request_id_middleware},
    state::AppState,
};

/// 构建实例路由，不绑定端口。业务状态独立装配，静态文档路由只初始化一次。
/// 集成测试能拿它做 oneshot，不必真起服务器。
pub fn router(state: AppState) -> Router {
    let router = Router::new()
        .route("/api/v1/i18n/capabilities", get(i18n::capabilities))
        .route(
            "/api/v1/me/preferences",
            get(user::preferences::get)
                .patch(user::preferences::update)
                .layer(axum::extract::DefaultBodyLimit::max(2 * 1024)),
        )
        .route("/healthz", get(liveness))
        .route("/readyz", get(readiness))
        // .nest(
        //     user::USER_MOUNT,
        //     Router::new().route("/register", post(user::handler::register)),
        // )
        .route(
            "/api/v1/me/invitations",
            get(invitations::handler::overview),
        )
        .route(
            "/api/v1/me/invitations/code",
            post(invitations::handler::create_code),
        )
        .route(
            "/api/v1/me/invitations/records",
            get(invitations::handler::records),
        )
        .route("/api/v1/me/coins/wallet", get(coins::handler::user_wallet))
        .route(
            "/api/v1/me/coins/login-reward",
            post(coins::login_reward::claim),
        )
        .route(
            "/api/v1/me/coins/entries",
            get(coins::handler::user_entries),
        )
        .route(
            "/api/v1/me/account-deletion",
            get(account_deletion::handler::get).post(account_deletion::handler::create),
        )
        .route(
            "/api/v1/me/account-deletion/{id}/cancel",
            post(account_deletion::handler::cancel),
        )
        .merge(dictionary::handler::router())
        .merge(follow_along::router())
        .merge(recognition::student_routes())
        .merge(wordlists::handler::router())
        .merge(check_ins::router())
        .merge(learning_tasks::handler::router())
        .merge(question_bank::handler::router())
        .merge(learning_memory::handler::router())
        .merge(avatar::router())
        .merge(teacher_classes::router())
        .merge(teacher_certification::router())
        .nest(admin::ADMIN_MOUNT, admin::router(state.clone()))
        .nest(
            auth::AUTH_MOUNT,
            Router::new()
                .route("/login", post(auth::handler::login))
                .route(
                    "/refresh",
                    post(auth::handler::refresh_token).head(auth::handler::refresh_recovery),
                )
                .route("/logout", post(auth::handler::logout))
                .route(
                    "/account/deletion-code",
                    post(auth::handler::request_account_deletion_code),
                )
                .route(
                    "/account",
                    axum::routing::delete(auth::handler::confirm_account_deletion),
                )
                .route("/register", post(auth::handler::register))
                .route("/password/forgot", post(auth::security::forgot_password))
                .route("/password/reset", post(auth::security::reset_password))
                .route("/password/change", post(auth::security::change_password))
                .route("/login-otp", post(auth::handler::login_otp))
                .route("/me", get(auth::handler::me)),
        )
        .route(
            "/api/v1/me",
            get(user::handler::me)
                .patch(user::handler::update_profile)
                .layer(axum::extract::DefaultBodyLimit::max(2 * 1024)),
        )
        .route(
            "/api/v1/me/learning-settings/promote",
            axum::routing::post(user::handler::promote)
                .layer(axum::extract::DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/v1/me/learning-settings",
            axum::routing::put(user::handler::update_learning_settings)
                .post(user::handler::initialize_learning_settings)
                .patch(user::handler::update_learning_variant)
                .layer(axum::extract::DefaultBodyLimit::max(2 * 1024)),
        )
        .nest(
            "/api/v1/me/contact",
            Router::new()
                .route(
                    "/verification-code",
                    post(auth::security::verification_code),
                )
                .route("/bind-code", post(auth::security::bind_code))
                .route("/bind", post(auth::security::bind))
                .route("/unbind", post(auth::security::unbind)),
        )
        .nest(
            otp::OTP_MOUNT,
            Router::new().route("/send", post(otp::handler::send_otp)),
        );
    // Swagger UI 仅在 `swagger` feature 开启时挂载：/swagger-ui 页面，spec 在 /api-docs/openapi.json。
    // release 默认不带此 feature —— 不暴露接口清单、二进制也不含 UI 资源。
    #[cfg(feature = "swagger")]
    let router = router.merge(swagger_routes());

    // 全部路由（包括可选的 Swagger UI）组装完成后，再统一挂载观测中间件。
    // Axum 的 layer 后添加者先执行：Request ID 必须先写入 Extensions，
    // TraceLayer 的 make_span_with 才能读取并关联后续日志。
    let router = router
        .route_layer(middleware::from_fn(api::meaning::negotiate))
        .route_layer(middleware::from_fn_with_state(state.clone(),question_bank::learning::capability_guard))
        .route_layer(middleware::from_fn_with_state(state.clone(), learning_tasks::plans::admission::admit))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            admin::authorization::enforce_business_access,
        ))
        .layer(middleware::from_fn(reliability::boundary))
        .layer(
            TraceLayer::new_for_http()
                // 只记录 method/path/request_id；不要记录 headers，Cookie 中含 refresh token。
                .make_span_with(|req: &axum::http::Request<_>| {
                    let request_id = req
                        .extensions()
                        .get::<RequestId>()
                        .expect("request id middleware must run first");

                    tracing::info_span!(
                        "http.request",
                        request_id = %request_id,
                        method = match req.method().as_str() { "GET" => "GET", "POST" => "POST", "PUT" => "PUT", "PATCH" => "PATCH", "DELETE" => "DELETE", "HEAD" => "HEAD", "OPTIONS" => "OPTIONS", _ => "OTHER" },
                        route = req.extensions().get::<axum::extract::MatchedPath>().map(|path| path.as_str()).unwrap_or("unmatched"),
                        service_version = option_env!("TSZ_BUILD_SHA").unwrap_or("unknown"),
                    )
                })
                .on_response(|response: &axum::http::Response<_>, latency: StdDuration, _span: &tracing::Span| {
                    tracing::info!(event = "http_response", status = response.status().as_u16(), elapsed_ms = latency.as_millis() as u64);
                })
                .on_failure(()),
        )
        .layer(middleware::from_fn_with_state(state.clone(), i18n::output::localize_request))
        .layer(middleware::from_fn(request_id_middleware));

    router.with_state(state)
}

// Cache only state-free documentation routes. SwaggerUi puts the immutable
// OpenAPI document behind an Arc, so cloning the Router shares the document
// without rebuilding or deep-cloning its schema. AppState and all middleware
// are attached afterwards by router(), independently for each application.
#[cfg(feature = "swagger")]
fn swagger_routes() -> Router<AppState> {
    use std::sync::OnceLock;
    use utoipa::OpenApi;
    use utoipa_swagger_ui::SwaggerUi;

    static ROUTES: OnceLock<Router<AppState>> = OnceLock::new();
    ROUTES
        .get_or_init(|| {
            SwaggerUi::new("/swagger-ui")
                .url("/api-docs/openapi.json", crate::openapi::ApiDoc::openapi())
                .into()
        })
        .clone()
}

// 存活：纯进程检查，不碰DB
async fn liveness() -> impl IntoResponse {
    (StatusCode::OK, Json(json!({"status": "ok"})))
}

// 就绪：DB连通性检查
async fn readiness(
    State(pool): State<PgPool>,
    State(redis): State<RedisPool>,
) -> impl IntoResponse {
    // 1) 探 DB
    if let Err(e) = sqlx::query("SELECT 1").execute(&pool).await {
        tracing::error!(
            event = "readiness_database_failed",
            error_kind = crate::safe_log::error_kind(&e)
        );
        return unavailable("database connection failed");
    }

    // 2) 探 Redis
    match redis.get().await {
        Ok(mut conn) => {
            if let Err(e) = deadpool_redis::redis::cmd("PING")
                .query_async::<()>(&mut conn)
                .await
            {
                tracing::error!(
                    event = "readiness_redis_failed",
                    error_kind = crate::safe_log::error_kind(&e)
                );
                return unavailable("redis connection failed");
            }
        }
        Err(e) => {
            tracing::error!(
                event = "readiness_redis_failed",
                error_kind = crate::safe_log::error_kind(&e)
            );
            return unavailable("redis connection failed");
        }
    }

    (StatusCode::OK, Json(json!({"status": "ready"})))
}

fn unavailable(reason: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"status": "unavailable", "reason": reason})),
    )
}

/// 总入口：读配置 -> 绑端口 -> serve。绑socket的部分不适合单测
/// 所以和 router() 分开，让逻辑（router）可测、启动（run）够薄。
pub async fn run(config: Config, pool: PgPool, redis: deadpool_redis::Pool) -> anyhow::Result<()> {
    let services = startup::Services::prepare(&config)?;

    // 启动即迁移：migrations/ 于编译期内嵌进二进制（sqlx 的 `migrate` feature），
    // 部署到空库时自动建表/升级——裸机部署无需单独跑 `sqlx migrate run`，二进制自带迁移。
    // 放在 bind 之前：迁移未完成不开始收流量，避免 readyz 过早报 ready。
    // 并发安全：sqlx 迁移持有 Postgres advisory lock，多实例同时启动只有一个真正执行。
    sqlx::migrate!("./migrations").run(&pool).await?;
    lexicon_next::backfill_learning_publications(&pool).await?;
    check_ins::backfill(&pool).await?;
    speech::preview::PreviewRepository::new(pool.clone())
        .ensure_catalog_voices()
        .await?;
    tracing::info!("database migrations applied");

    // Migrations use the maintenance pool; application connections have bounded SQL.
    pool.close().await;
    let pool = platform::db::connect_with_practice(
        &config.database_url,
        config
            .test_resources
            .as_ref()
            .filter(|_| config.test_resource_purge_enabled),
        config.database_max_connections,
    )
    .await?;

    // 预热 dummy_hash 的 OnceLock：它是 not-found 登录分支做时序平衡用的 Argon2id 哈希，
    // 首次调用会同步算 ~250ms。放在 bind 之前、于启动线程上一次性付清，
    // 免得第一个打到不存在账号的登录请求在 async worker 上现算、拖慢当时的在途请求。
    let _ = platform::dummy_hash();

    let addr = std::net::SocketAddr::new(config.bind_ip, config.port.get());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("listening on {addr}");

    // 建两个 realm 的TokenManager, secret + access TTL 从 config 读取
    let token_manager = Arc::new(TokenManager::new(
        &config.jwt_secret,
        Realm::Web,
        Duration::minutes(config.access_ttl_minutes as i64),
    ));
    let admin_token_manager = Arc::new(TokenManager::new(
        &config.admin_jwt_secret,
        Realm::Admin,
        Duration::minutes(config.admin_access_ttl_minutes as i64),
    ));

    let otp_service = Arc::new(OtpService::new(
        OtpStore::new(redis.clone()),
        // 当前所有 OTP（包括 account_deletion）使用 Mock 通道的临时固定码。
        // sender 日志不得包含验证码或联系方式，真实 provider 后续替换此装配点。
        OtpSender::Mock,
        StdDuration::from_secs(config.otp_cooldown_seconds), // cooldown
        config.otp_daily_limit,                              // daily_limit
        StdDuration::from_secs(config.otp_ttl_minutes * 60), // ttl
        config.otp_max_attempts.get(),                       // NonZeroU8 → u8，兑现了！
    ));
    let invitation_reward_amount = config.active_invitation_reward_amount();
    let state = AppState {
        interface_languages: config.interface_languages,
        start_gate: Arc::new(crate::learning_tasks::plans::admission::StartGate::new(
            pool.options().get_max_connections(),
        )),
        pool,
        token_manager,
        admin_token_manager,
        related_search_cursor_key: Arc::from(config.admin_jwt_secret.as_bytes()),
        refresh_ttl: Duration::days(config.refresh_ttl_days as i64),
        admin_refresh_ttl: Duration::days(config.admin_refresh_ttl_days as i64),
        redis,
        login_throttle_prefix: "auth:login:".to_owned(),
        surface_policy_prefix: crate::lexicon::surface_policy::SURFACE_POLICY_PREFIX.to_owned(),
        otp_service,
        cookie_secure: config.cookie_secure,
        invitation_reward_amount,
        login_reward_enabled: config.login_reward_enabled,
        learning_memory_enabled: config.learning_memory_enabled,
        learning_skills_enabled: config.learning_skills_enabled,
        handwriting: services.handwriting,
        object_storage: services.storage,
        test_resources: config.test_resources.map(Arc::new),
        test_resource_purge_enabled: config.test_resource_purge_enabled,
        avatar_public_base_url: config.avatar_public_base_url,
        speech_provider: services.speech,
        follow_along_speech: services.follow_along,
        dictation_auto_review_batch: config.dictation_auto_review_batch,
        dictation_bulk_approval: config.dictation_bulk_approval,
        smart_lexicon_v3_flags: config.smart_lexicon_v3_flags,
        notification_hub: Default::default(),
        lexicon_probe: Default::default(),
        board_reads: Default::default(),
        choice_preview_cache: Default::default(),
        vocabulary_agent: services.agent,
        multiselect_review_enabled: config.multiselect_review_enabled,
        private_recommendations_enabled: config.private_recommendations_enabled,
        private_recommendations_run_id: config.private_recommendations_run_id,
        lexicon_next_sentence_publication_required: config
            .lexicon_next_sentence_publication_required,
        lexicon_next_example_review_required: config.lexicon_next_example_review_required,
        lexicon_next_entry_assistant_enabled: config.lexicon_next_entry_assistant_enabled,
        class_name_suggestions_shared: config.class_name_suggestions_shared,
        translation_reviewer: services.reviewer,
    };

    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let (workers_done, workers_exited) = tokio::sync::oneshot::channel();
    let supervise_workers = !config.deployment_smoke_only;
    let workers = supervise_workers.then(|| {
        let worker_state = state.clone();
        let port = config.port.get();
        let owner = std::env::var_os("TSZ_WORKER_SLOT_FILE").map(Into::into);
        tokio::spawn(async move {
            let result = deployment_workers::run(worker_state, port, owner, shutdown).await;
            if let Err(error) = &result {
                tracing::error!(
                    port,
                    event = "deployment_worker_supervisor_failed",
                    error_kind = safe_log::error_kind(error.as_ref())
                );
            }
            let _ = workers_done.send(());
            result
        })
    });

    // Stop taking new HTTP connections and worker batches at the same signal.
    let notify_workers = stop.clone();
    let notification_hub = state.notification_hub.clone();
    let served = axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        // A failed supervisor cannot take ownership later. Drain HTTP so the
        // deployment controller sees the failure and systemd can restart us.
        tokio::select! {
            _ = shutdown_signal() => {}
            _ = workers_exited, if supervise_workers => {}
        }
        notification_hub.stop();
        let _ = notify_workers.send(true);
    })
    .await;
    let _ = stop.send(true);
    if let Some(workers) = workers {
        workers.await??;
    }
    served?;
    Ok(())
}

/// 等待停机信号：SIGTERM（systemd/容器）或 SIGINT（Ctrl+C），任一到达即返回。
async fn shutdown_signal() {
    use tokio::signal;

    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("shutdown signal received, starting graceful shutdown");
}
