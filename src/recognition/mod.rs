//! Version-pinned recognition practice. Separate authorization and progress from tasks.
pub(crate) mod admin;
mod curriculum;
pub(crate) mod dto;
mod grammar;
mod groups;
mod material;
mod pool;
mod relations;
mod suggestions;
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath, ApiQuery},
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, header},
    routing::{get, post},
};
use dto::*;
use serde_json::{Value, json};
use sqlx::types::Json as DbJson;
use uuid::Uuid;
type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;
fn invalid(message: &str) -> AppError {
    AppError::unprocessable(ErrorCode::InvalidRequestBody, message)
}
fn conflict(message: &str) -> AppError {
    AppError::conflict(ErrorCode::RevisionConflict, None, message)
}
fn no_store(router: Router<AppState>) -> Router<AppState> {
    router.layer(axum::middleware::map_response(
        |mut res: axum::response::Response| async move {
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("private, no-store"),
            );
            res
        },
    ))
}
pub(crate) fn admin_routes() -> Router<AppState> {
    no_store(
        Router::new()
            .route("/overview", get(admin::overview))
            .route("/index", post(admin::index))
            .route("/items", get(admin::items))
            .route("/options", get(admin::options))
            .route("/batches", post(admin::create))
            .route("/batches/{id}/step", post(admin::step))
            .route("/batches/{id}/control", post(admin::control))
            .route("/review", post(admin::review)),
    )
}

pub(crate) mod student;
pub(crate) fn student_routes() -> Router<AppState> {
    no_store(
        Router::new()
            .route("/api/v1/me/free-practice", post(student::open))
            .route("/api/v1/me/free-practice/answer", post(student::answer))
            .route("/api/v1/me/free-practice/next", post(student::advance)),
    )
}
