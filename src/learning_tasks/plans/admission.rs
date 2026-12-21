//! Admission is per API process, shared by every clone of AppState.
//! Queueing holds neither a database connection nor an account lock.
use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{
    body::{Body, Bytes, HttpBody},
    extract::{FromRequest, MatchedPath, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::Response,
};
use std::time::Duration;
use tokio::sync::Semaphore;

const MAX_WAITERS: usize = 1024;
const MAX_WAIT: Duration = Duration::from_millis(1500);
const RETRY_AFTER_SECONDS: u64 = 1;

// Retain Axum's default per-request limit. Reserve the full limit for
// streams of unknown length, separately for starts and progress requests.
const MAX_BODY: u64 = 2 * 1024 * 1024;
const BUFFER_BUDGET: usize = 32 * 1024 * 1024;

struct Lane {
    active: Semaphore,
    queue: Semaphore,
    buffers: Semaphore,
    wait: Duration,
    busy: fn() -> AppError,
}

impl Lane {
    fn new(active: usize, waiting: usize, wait: Duration, busy: fn() -> AppError) -> Self {
        Self {
            active: Semaphore::new(active),
            queue: Semaphore::new(waiting),
            buffers: Semaphore::new(BUFFER_BUDGET),
            wait,
            busy,
        }
    }
}

pub(crate) struct StartGate {
    start: Lane,
    progress: Lane,
}

impl StartGate {
    pub(crate) fn new(connections: u32) -> Self {
        let slots = (connections - connections.div_ceil(4)).max(1) as usize;
        Self {
            start: Lane::new(slots, MAX_WAITERS, MAX_WAIT, || {
                AppError::rate_limited(ErrorCode::LearningStartBusy, "learning start busy")
                    .with_retry_after(RETRY_AFTER_SECONDS)
            }),
            progress: Lane::new(
                connections.div_ceil(2).max(1) as usize,
                4096,
                Duration::from_secs(12),
                || AppError::unavailable(ErrorCode::ServiceUnavailable, "练习服务繁忙，请稍后重试"),
            ),
        }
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
    let lane = if start {
        &state.start_gate.start
    } else {
        &state.start_gate.progress
    };
    let waiting = lane.queue.try_acquire().map_err(|_| (lane.busy)())?;
    let queued = tokio::time::Instant::now();
    let deadline = queued + lane.wait;
    let (parts, body) = request.into_parts();
    let mut buffered = None;
    let request = if parts.method == Method::POST {
        let bound = body.size_hint().upper().unwrap_or(MAX_BODY).min(MAX_BODY);
        buffered = Some(
            lane.buffers
                .try_acquire_many(bound as u32)
                .map_err(|_| (lane.busy)())?,
        );
        let bytes = tokio::time::timeout_at(
            deadline,
            Bytes::from_request(Request::from_parts(parts.clone(), body), &state),
        )
        .await
        .map_err(|_| (lane.busy)())?
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                AppError::request_error(ErrorCode::PayloadTooLarge, "request body is too large")
            } else {
                AppError::request_error(ErrorCode::InvalidRequestBody, "invalid request body")
            }
        })?;
        Request::from_parts(parts, Body::from(bytes))
    } else {
        drop(body);
        Request::from_parts(parts, Body::empty())
    };
    let _active = tokio::time::timeout_at(deadline, lane.active.acquire())
        .await
        .map_err(|_| (lane.busy)())?
        .map_err(|_| (lane.busy)())?;
    drop(waiting);
    tracing::info!(
        event = if start {
            "plan_start_admission"
        } else {
            "learning_progress_admission"
        },
        wait_us = queued.elapsed().as_micros() as u64
    );
    let response = next.run(request).await;
    drop(buffered);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn cancelled_waiter_returns_capacity_and_the_next_start_can_enter() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(20)
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let state = AppState::for_test(pool);
        let gate = state.start_gate.clone();
        let app = crate::router(state);
        let busy = gate.start.active.try_acquire_many(15).unwrap();
        let request = || {
            Request::post("/api/v1/me/learning-plans/00000000-0000-0000-0000-000000000001/runs")
                .body(Body::from("test"))
                .unwrap()
        };
        {
            let mut waiting = Box::pin(app.clone().oneshot(request()));
            assert!(futures_util::poll!(&mut waiting).is_pending());
            assert_eq!(gate.start.queue.available_permits(), MAX_WAITERS - 1);
            assert_eq!(gate.start.buffers.available_permits(), BUFFER_BUDGET - 4);
        }
        assert_eq!(gate.start.queue.available_permits(), MAX_WAITERS);
        assert_eq!(gate.start.buffers.available_permits(), BUFFER_BUDGET);
        drop(busy);
        assert_eq!(app.oneshot(request()).await.unwrap().status(), 401);
        assert_eq!(gate.start.active.available_permits(), 15);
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
        let held = gate.progress.active.try_acquire_many(10).unwrap();
        for builder in [
            Request::post("/api/v1/me/learning-runs/00000000-0000-0000-0000-000000000001/answers"),
            Request::get("/api/v1/me/learning-runs/00000000-0000-0000-0000-000000000001/questions"),
        ] {
            let mut waiting = Box::pin(app.clone().oneshot(builder.body(Body::empty()).unwrap()));
            assert!(futures_util::poll!(&mut waiting).is_pending());
            assert_eq!(gate.start.active.available_permits(), 15);
        }
        drop(held);
        assert_eq!(gate.progress.active.available_permits(), 10);
    }

    #[tokio::test]
    async fn full_queues_and_question_reads_never_poll_the_body() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let state = AppState::for_test(pool);
        let gate = state.start_gate.clone();
        let app = crate::router(state);
        let _starts = gate
            .start
            .queue
            .try_acquire_many(MAX_WAITERS as u32)
            .unwrap();
        let answers = gate.progress.queue.try_acquire_many(4096).unwrap();
        let unread =
            || Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>());
        for (builder, expected) in [
            (
                Request::post(
                    "/api/v1/me/learning-plans/00000000-0000-0000-0000-000000000001/runs",
                ),
                429,
            ),
            (
                Request::post(
                    "/api/v1/me/learning-runs/00000000-0000-0000-0000-000000000001/answers",
                ),
                503,
            ),
        ] {
            let response = tokio::time::timeout(
                Duration::from_secs(1),
                app.clone().oneshot(builder.body(unread()).unwrap()),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(response.status(), expected);
        }
        drop(answers);
        let page =
            Request::get("/api/v1/me/learning-runs/00000000-0000-0000-0000-000000000001/questions")
                .body(unread())
                .unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), app.oneshot(page))
                .await
                .unwrap()
                .unwrap()
                .status(),
            401
        );
    }

    #[tokio::test]
    async fn overload_precedes_auth_and_does_not_block_answers() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let state = AppState::for_test(pool);
        let gate = state.start_gate.clone();
        let _active = gate.start.active.try_acquire().unwrap();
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
        let _full = gate
            .start
            .queue
            .try_acquire_many(MAX_WAITERS as u32)
            .unwrap();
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
