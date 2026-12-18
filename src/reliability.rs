//! Request boundaries do not imply that a timed-out write was rolled back.
use crate::error::{AppError, ErrorCode};
use axum::{
    extract::{MatchedPath, Request},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::FutureExt;
use std::{panic::AssertUnwindSafe, time::Duration};

// A generation step may use 43 seconds inside the Agent. Bound the preparation,
// refresh/advance calls and their response bodies together, leaving time for the
// post-dispatch access and revision checks before the HTTP boundary expires.
const GENERATION_AGENT_SECONDS: u64 = 50;
// Studio uses a single deadline across request parsing, dispatch and streaming.
const STUDIO_CHAT_SECONDS: u64 = 165;
#[derive(Clone, Copy)]
pub(crate) struct GenerationAgentDeadline(pub tokio::time::Instant);

// Status lookup (10s), one review (46s) and recording metadata (8s) share
// a single work budget. Leave another 10s for revalidation and receipts.
const PREVIEW_WORK_SECONDS: u64 = 65;
#[derive(Clone, Copy)]
pub(crate) struct PublicationPreviewDeadline(pub tokio::time::Instant);

pub async fn boundary(mut request: Request, next: Next) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|route| route.as_str())
        .unwrap_or("");
    let seconds = if route == "/readyz" {
        4
    } else if matches!(
        route,
        "/api/v1/admin/lexicon-next/entries/{id}/generation/assistant"
            | "/api/v1/admin/lexicon-next/entries/{id}/generation/example-assistant"
    ) && request.method() == axum::http::Method::POST
    {
        // Leave time for a fresh access check and the editor's 30s HTTP timeout.
        request.extensions_mut().insert(GenerationAgentDeadline(
            tokio::time::Instant::now() + Duration::from_secs(26),
        ));
        28
    } else if route == "/api/v1/admin/lexicon-next/studio/yuque" {
        // Leave time after the 25s download for decoding and a fresh access check.
        28
    } else if route == "/api/v1/admin/lexicon-next/studio/chat"
        && request.method() == axum::http::Method::POST
    {
        request.extensions_mut().insert(GenerationAgentDeadline(
            tokio::time::Instant::now() + Duration::from_secs(STUDIO_CHAT_SECONDS),
        ));
        STUDIO_CHAT_SECONDS
    } else if route == "/api/v1/admin/lexicon-next/entries/{id}/generation"
        && request.method() == axum::http::Method::POST
    {
        request.extensions_mut().insert(GenerationAgentDeadline(
            tokio::time::Instant::now() + Duration::from_secs(GENERATION_AGENT_SECONDS),
        ));
        GENERATION_AGENT_SECONDS + 5
    } else if route == "/api/v1/admin/lexicon-next/entries/{id}/publication-preview"
        && request.method() == axum::http::Method::POST
    {
        request.extensions_mut().insert(PublicationPreviewDeadline(
            tokio::time::Instant::now() + Duration::from_secs(PREVIEW_WORK_SECONDS),
        ));
        PREVIEW_WORK_SECONDS + 10
    } else if route.contains("/speech/")
        || route.contains("/audio")
        || route.contains("/avatar")
        || route.contains("/teacher-certification")
        || route.contains("/teacher-applications")
    {
        60
    } else {
        20
    };
    match tokio::time::timeout(
        Duration::from_secs(seconds),
        AssertUnwindSafe(next.run(request)).catch_unwind(),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => {
            tracing::error!(event = "http_panic");
            AppError::internal(anyhow::anyhow!("handler panic")).into_response()
        }
        Err(_) => {
            tracing::warn!(event = "http_timeout");
            AppError::unavailable(
                ErrorCode::ServiceUnavailable,
                "request timed out; outcome may be unknown",
            )
            .into_response()
        }
    }
}
