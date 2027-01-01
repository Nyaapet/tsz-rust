//! Version-pinned recognition practice. Separate authorization and progress from tasks.
pub(crate) mod dto;
use crate::{
    api::ApiJson,
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{Json, Router, extract::State, http::header, routing::post};
use dto::*;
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

pub(crate) mod student;
pub(crate) fn student_routes() -> Router<AppState> {
    no_store(
        Router::new()
            .route("/api/v1/me/free-practice", post(student::open))
            .route("/api/v1/me/free-practice/answer", post(student::answer))
            .route("/api/v1/me/free-practice/next", post(student::advance)),
    )
}
