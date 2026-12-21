//! Admission is per API process, shared by every clone of AppState.
//! Queueing holds neither a database connection nor an account lock.
use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, MatchedPath, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::Response,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const MAX_WAITERS: usize = 1024;
const MAX_WAIT: Duration = Duration::from_millis(1500);
const RETRY_AFTER_SECONDS: u64 = 1;

pub(crate) struct StartGate {
    active: Arc<Semaphore>,
    queue: Semaphore,
    progress: Semaphore,
    progress_queue: Semaphore,
}

impl StartGate {
    pub(crate) fn new(connections: u32) -> Self {
        // Leave at least a quarter of the pool for answers and other traffic.
        let slots = (connections - connections.div_ceil(4)).max(1) as usize;
        Self {
            active: Arc::new(Semaphore::new(slots)),
            queue: Semaphore::new(MAX_WAITERS),
            // Bound the number of competing pool borrowers, including auth and
            // legacy capability checks. Idle connections stay in the same pool.
            progress: Semaphore::new(connections.div_ceil(2).max(1) as usize),
            progress_queue: Semaphore::new(4096),
        }
    }
    async fn enter(&self) -> Result<OwnedSemaphorePermit, AppError> {
        let busy = || {
            AppError::rate_limited(ErrorCode::LearningStartBusy, "learning start busy")
                .with_retry_after(RETRY_AFTER_SECONDS)
        };
        let _queued = self.queue.try_acquire().map_err(|_| busy())?;
        tokio::time::timeout(MAX_WAIT, self.active.clone().acquire_owned())
            .await
            .map_err(|_| busy())?
            .map_err(|_| busy())
    }
}

// This layer must wrap capability_guard: older clients are authenticated
// and checked against the database there, before the handler runs.
pub(crate) async fn admit(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let path = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    let progress = matches!(
        (request.method(), path),
        (&Method::POST, Some("/api/v1/me/learning-runs/{id}/answers"))
            | (
                &Method::GET | &Method::HEAD,
                Some("/api/v1/me/learning-runs/{id}/questions")
            )
    );
    let start =
        request.method() == Method::POST && path == Some("/api/v1/me/learning-plans/{id}/runs");
    if !start && !progress {
        return Ok(next.run(request).await);
    }
    // Wait for the bounded JSON body before occupying an active slot.
    let (parts, body) = request.into_parts();
    let bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), &state)
        .await
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                AppError::request_error(ErrorCode::PayloadTooLarge, "request body is too large")
            } else {
                AppError::request_error(ErrorCode::InvalidRequestBody, "invalid request body")
            }
        })?;
    let queued = std::time::Instant::now();
    if progress {
        let gate = &state.start_gate;
        let busy =
            || AppError::unavailable(ErrorCode::ServiceUnavailable, "练习服务繁忙，请稍后重试");
        let waiting = gate.progress_queue.try_acquire().map_err(|_| busy())?;
        // Leave time for processing within the Web request's 15-second deadline.
        let _permit = tokio::time::timeout(Duration::from_secs(12), gate.progress.acquire())
            .await
            .map_err(|_| busy())?
            .map_err(|_| busy())?;
        drop(waiting);
        tracing::info!(
            event = "learning_progress_admission",
            wait_us = queued.elapsed().as_micros() as u64
        );
        return Ok(next
            .run(Request::from_parts(parts, Body::from(bytes)))
            .await);
    }
    let _permit = state.start_gate.enter().await?;
    tracing::info!(
        event = "plan_start_admission",
        wait_us = queued.elapsed().as_micros() as u64
    );
    Ok(next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn cancelled_waiter_returns_capacity_and_the_next_start_can_enter() {
        let gate = StartGate::new(20);
        let busy = gate.active.try_acquire_many(15).unwrap();
        {
            let mut waiting = Box::pin(gate.enter());
            assert!(futures_util::poll!(&mut waiting).is_pending());
            assert_eq!(gate.queue.available_permits(), MAX_WAITERS - 1);
        }
        assert_eq!(gate.queue.available_permits(), MAX_WAITERS);
        drop(busy);
        let active = gate.enter().await.unwrap();
        assert_eq!(gate.active.available_permits(), 14);
        drop(active);
        assert_eq!(gate.active.available_permits(), 15);
    }

    #[tokio::test]
    async fn answer_and_page_share_capacity_without_blocking_start() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(20)
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let state = AppState::for_test(pool);
        let gate = state.start_gate.clone();
        let app = crate::router(state);
        let held = gate.progress.try_acquire_many(10).unwrap();
        for builder in [
            Request::post("/api/v1/me/learning-runs/00000000-0000-0000-0000-000000000001/answers"),
            Request::get("/api/v1/me/learning-runs/00000000-0000-0000-0000-000000000001/questions"),
        ] {
            let mut waiting = Box::pin(app.clone().oneshot(builder.body(Body::empty()).unwrap()));
            assert!(futures_util::poll!(&mut waiting).is_pending());
            assert_eq!(gate.active.available_permits(), 15);
        }
        drop(held);
        assert_eq!(gate.progress.available_permits(), 10);
    }

    #[tokio::test]
    async fn overload_precedes_auth_and_does_not_block_answers() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let state = AppState::for_test(pool);
        let gate = state.start_gate.clone();
        let _active = gate.enter().await.unwrap();
        let app = crate::router(state);
        let request = |path: &str| Request::post(path).body(Body::empty()).unwrap();
        let path = "/api/v1/me/learning-plans/00000000-0000-0000-0000-000000000001/runs";
        let response = app.clone().oneshot(request(path)).await.unwrap();
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()["retry-after"], "1");
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["code"],
            "learning_start_busy"
        );
        let _full = gate.queue.try_acquire_many(MAX_WAITERS as u32).unwrap();
        assert_eq!(
            app.clone().oneshot(request(path)).await.unwrap().status(),
            429
        );
        assert_eq!(
            app.oneshot(request(
                "/api/v1/me/learning-runs/00000000-0000-0000-0000-000000000001/answers"
            ))
            .await
            .unwrap()
            .status(),
            401
        );
    }
}
