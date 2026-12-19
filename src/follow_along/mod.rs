pub(crate) mod dto;
pub(crate) mod service;
pub(crate) mod source;

use crate::{
    api::{ApiJson, ApiPath},
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    speech::follow_along::{MAX_WAV_BYTES, validate_wav},
    state::AppState,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State, rejection::BytesRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    routing::{get, post, put},
};
use dto::*;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/me/wordlists/{wordlist_id}/follow-along",
            get(availability).post(start),
        )
        .route(
            "/api/v1/me/wordlists/{wordlist_id}/follow-along/entry",
            get(entry),
        )
        .route("/api/v1/me/follow-along-runs/{run_id}", get(run))
        .route(
            "/api/v1/me/follow-along-runs/{run_id}/questions/{question_id}/audio",
            get(audio),
        )
        .route(
            "/api/v1/me/follow-along-runs/{run_id}/questions/{question_id}/attempts/{attempt_id}",
            put(assess)
                .layer(DefaultBodyLimit::max(MAX_WAV_BYTES))
                .delete(cancel),
        )
        .route("/api/v1/me/learning-runs/{run_id}/questions/{question_id}/practice-audio/{kind}", get(crate::learning_tasks::audio::practice_audio))
        .route("/api/v1/me/learning-runs/{run_id}/questions/{question_id}/follow-along/audio", get(task_audio))
        .route("/api/v1/me/learning-runs/{run_id}/questions/{question_id}/follow-along/attempts/{attempt_id}",
            put(task_assess).layer(DefaultBodyLimit::max(MAX_WAV_BYTES)).delete(task_cancel))
        .route(
            "/api/v1/me/follow-along-runs/{run_id}/advance",
            post(advance),
        )
        .route("/api/v1/me/class-tasks/{run_id}/questions/{question_id}/follow-along/audio", get(class_audio))
        .route("/api/v1/me/class-tasks/{run_id}/questions/{question_id}/follow-along/attempts/{attempt_id}",
            put(class_assess).layer(DefaultBodyLimit::max(MAX_WAV_BYTES)).delete(class_cancel))
        .route("/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/follow-along/audio",get(class_remedy_audio))
        .route("/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/follow-along/attempts/{attempt_id}",put(class_remedy_assess).layer(DefaultBodyLimit::max(MAX_WAV_BYTES)).delete(class_remedy_cancel))
        .route("/api/v1/me/follow-along-runs/{run_id}/finish", post(finish))
}

fn private<T: Serialize>(value: T) -> (HeaderMap, Json<T>) {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    (headers, Json(value))
}

fn wants_readiness(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|item| item.trim() == "follow-along-readiness-v1")
        })
}

#[utoipa::path(get, path="/api/v1/me/wordlists/{wordlist_id}/follow-along/entry", tag="follow_along",
    params(("wordlist_id"=Uuid, Path), ("x-tsz-learning-capabilities"=Option<String>, Header,
        description="follow-along-readiness-v1 also enables the entry for resumable rounds.")), security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongEntry), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn entry(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(wordlist): ApiPath<Uuid>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<FollowAlongEntry>), AppError> {
    Ok(private(
        service::entry(&state, &auth, wordlist, wants_readiness(&headers)).await?,
    ))
}

#[utoipa::path(get, path="/api/v1/me/wordlists/{wordlist_id}/follow-along", tag="follow_along",
    params(("wordlist_id"=Uuid, Path), ("x-tsz-learning-capabilities"=Option<String>, Header,
        description="follow-along-readiness-v1 negotiates the current practice state and accent.")), security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongAvailability), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn availability(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(wordlist): ApiPath<Uuid>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<FollowAlongAvailability>), AppError> {
    Ok(private(
        service::availability(&state, &auth, wordlist, wants_readiness(&headers)).await?,
    ))
}

#[utoipa::path(post, path="/api/v1/me/wordlists/{wordlist_id}/follow-along", tag="follow_along",
    params(("wordlist_id"=Uuid, Path)), request_body=FollowAlongOperation, security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongRun), (status=400), (status=401), (status=403), (status=404), (status=409), (status=503)))]
pub(crate) async fn start(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(wordlist): ApiPath<Uuid>,
    ApiJson(input): ApiJson<FollowAlongOperation>,
) -> Result<(HeaderMap, Json<FollowAlongRun>), AppError> {
    Ok(private(
        service::start(&state, &auth, wordlist, input.operation_id).await?,
    ))
}

#[utoipa::path(get, path="/api/v1/me/follow-along-runs/{run_id}", tag="follow_along",
    params(("run_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongRun), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn run(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(run): ApiPath<Uuid>,
) -> Result<(HeaderMap, Json<FollowAlongRun>), AppError> {
    Ok(private(service::get(&state, &auth, run).await?))
}

#[utoipa::path(get, path="/api/v1/me/follow-along-runs/{run_id}/questions/{question_id}/audio", tag="follow_along",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongAudio), (status=400), (status=401), (status=403), (status=404), (status=409), (status=503)))]
pub(crate) async fn audio(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((run, question)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<FollowAlongAudio>), AppError> {
    Ok(private(service::audio(&state, &auth, run, question).await?))
}

#[derive(ToSchema)]
#[schema(value_type=String, format=Binary)]
pub(crate) struct FollowAlongWav(Bytes);

impl FollowAlongWav {
    fn parse(headers: &HeaderMap, body: Result<Bytes, BytesRejection>) -> Result<Self, AppError> {
        let is_wav = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("audio/wav"));
        if !is_wav {
            return Err(AppError::bad_request(
                ErrorCode::UnsupportedAudioContentType,
                "录音类型必须是 audio/wav",
            ));
        }
        let wav = body.map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                AppError::request_error(ErrorCode::PayloadTooLarge, "录音超过六秒上限")
            } else {
                AppError::bad_request(ErrorCode::InvalidRequestBody, "无法读取录音")
            }
        })?;
        validate_wav(&wav)?;
        Ok(Self(wav))
    }
}

#[utoipa::path(put, path="/api/v1/me/follow-along-runs/{run_id}/questions/{question_id}/attempts/{attempt_id}", tag="follow_along",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    request_body(content=inline(FollowAlongWav), content_type="audio/wav", description="最多六秒的 16 kHz 单声道 PCM WAV"),
    responses((status=200, body=FollowAlongAssessment), (status=400), (status=401), (status=403), (status=404),
        (status=409, description="题目变更、来源不可用、尝试已取消或同一次评测仍在进行"), (status=413),
        (status=429, description="评测过于频繁", headers(("Retry-After" = u64, description = "限流窗口剩余秒数"))),
        (status=503)))]
pub(crate) async fn assess(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(HeaderMap, Json<FollowAlongAssessment>), AppError> {
    let FollowAlongWav(wav) = FollowAlongWav::parse(&headers, body)?;
    Ok(private(
        service::assess(
            state,
            auth,
            service::AttemptPath {
                run,
                question,
                attempt,
            },
            wav,
        )
        .await?,
    ))
}

#[utoipa::path(delete, path="/api/v1/me/follow-along-runs/{run_id}/questions/{question_id}/attempts/{attempt_id}", tag="follow_along",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=204), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn cancel(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    service::cancel(&state, &auth, run, question, attempt).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path="/api/v1/me/follow-along-runs/{run_id}/advance", tag="follow_along",
    params(("run_id"=Uuid, Path)), request_body=FollowAlongAdvance, security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongRun), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn advance(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(run): ApiPath<Uuid>,
    ApiJson(input): ApiJson<FollowAlongAdvance>,
) -> Result<(HeaderMap, Json<FollowAlongRun>), AppError> {
    Ok(private(service::advance(&state, &auth, run, input).await?))
}

#[utoipa::path(post, path="/api/v1/me/follow-along-runs/{run_id}/finish", tag="follow_along",
    params(("run_id"=Uuid, Path)), request_body=FollowAlongOperation, security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongRun), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn finish(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(run): ApiPath<Uuid>,
    ApiJson(input): ApiJson<FollowAlongOperation>,
) -> Result<(HeaderMap, Json<FollowAlongRun>), AppError> {
    Ok(private(
        service::finish(&state, &auth, run, input.operation_id).await?,
    ))
}

#[utoipa::path(get, path="/api/v1/me/learning-runs/{run_id}/questions/{question_id}/follow-along/audio", tag="follow_along",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongAudio), (status=400), (status=401), (status=403), (status=404), (status=409), (status=503)))]
pub(crate) async fn task_audio(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, question)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<FollowAlongAudio>), AppError> {
    use crate::learning_tasks::follow_along;
    let (mut tx, run) = follow_along::begin_run(&state.pool, &auth, id).await?;
    let q = follow_along::require_current(&mut tx, &auth, &run, question).await?;
    tx.commit().await.map_err(AppError::internal)?;
    let (url, expires_at) = crate::learning_tasks::audio::task_link(
        &state,
        &q.key,
        q.practice_run.as_deref(),
        id,
        question,
        "follow",
    )
    .await?;
    Ok(private(FollowAlongAudio { url, expires_at }))
}

#[utoipa::path(put, path="/api/v1/me/learning-runs/{run_id}/questions/{question_id}/follow-along/attempts/{attempt_id}", tag="follow_along",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    request_body(content=inline(FollowAlongWav), content_type="audio/wav", description="最多六秒的 16 kHz 单声道 PCM WAV"),
    responses((status=200, body=FollowAlongAssessment), (status=400), (status=401), (status=403), (status=404),
        (status=409), (status=413), (status=429, headers(("Retry-After" = u64))), (status=503)))]
pub(crate) async fn task_assess(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(HeaderMap, Json<FollowAlongAssessment>), AppError> {
    let FollowAlongWav(wav) = FollowAlongWav::parse(&headers, body)?;
    Ok(private(
        service::assess_task(
            state,
            auth,
            service::AttemptPath {
                run,
                question,
                attempt,
            },
            wav,
        )
        .await?,
    ))
}

#[utoipa::path(delete, path="/api/v1/me/learning-runs/{run_id}/questions/{question_id}/follow-along/attempts/{attempt_id}", tag="follow_along",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=204), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn task_cancel(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    service::cancel_task(
        &state,
        &auth,
        service::AttemptPath {
            run,
            question,
            attempt,
        },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path="/api/v1/me/class-tasks/{run_id}/questions/{question_id}/follow-along/audio", tag="teacher-classes",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongAudio), (status=401), (status=403), (status=404), (status=409), (status=503)))]
pub(crate) async fn class_audio(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((run, question)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<FollowAlongAudio>), AppError> {
    class_clip(&state, &auth, run, question, &headers, false).await
}

async fn class_clip(
    state: &AppState,
    auth: &AuthUser,
    run: Uuid,
    question: Uuid,
    headers: &HeaderMap,
    remedy: bool,
) -> Result<(HeaderMap, Json<FollowAlongAudio>), AppError> {
    let (tx, _, key) = crate::teacher_classes::practice::speech_attempt_context(
        state,
        auth,
        run,
        question,
        crate::teacher_classes::handler::assignment_v2(headers),
        remedy,
    )
    .await?;
    tx.commit().await.map_err(AppError::internal)?;
    let (url, expires_at) = crate::learning_tasks::audio::sign(state, &key).await?;
    Ok(private(FollowAlongAudio { url, expires_at }))
}

#[utoipa::path(put, path="/api/v1/me/class-tasks/{run_id}/questions/{question_id}/follow-along/attempts/{attempt_id}", tag="teacher-classes",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    request_body(content=inline(FollowAlongWav), content_type="audio/wav", description="最多六秒的 16 kHz 单声道 PCM WAV"),
    responses((status=200, body=FollowAlongAssessment), (status=400), (status=401), (status=403), (status=404), (status=409), (status=413), (status=429), (status=503)))]
pub(crate) async fn class_assess(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(HeaderMap, Json<FollowAlongAssessment>), AppError> {
    let FollowAlongWav(wav) = FollowAlongWav::parse(&headers, body)?;
    Ok(private(
        service::assess_class(
            state,
            auth,
            service::AttemptPath {
                run,
                question,
                attempt,
            },
            wav,
            crate::teacher_classes::handler::assignment_v2(&headers),
            false,
        )
        .await?,
    ))
}

#[utoipa::path(delete, path="/api/v1/me/class-tasks/{run_id}/questions/{question_id}/follow-along/attempts/{attempt_id}", tag="teacher-classes",
    params(("run_id"=Uuid, Path), ("question_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=204), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn class_cancel(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    service::cancel_class(
        &state,
        &auth,
        service::AttemptPath {
            run,
            question,
            attempt,
        },
        crate::teacher_classes::handler::assignment_v2(&headers),
        false,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path="/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/follow-along/audio", tag="teacher-classes",
    params(("work_id"=Uuid, Path), ("remedy_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=200, body=FollowAlongAudio), (status=401), (status=403), (status=404), (status=409), (status=503)))]
pub(crate) async fn class_remedy_audio(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((run, question)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<FollowAlongAudio>), AppError> {
    class_clip(&state, &auth, run, question, &headers, true).await
}

#[utoipa::path(put, path="/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/follow-along/attempts/{attempt_id}", tag="teacher-classes",
    params(("work_id"=Uuid, Path), ("remedy_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    request_body(content=inline(FollowAlongWav), content_type="audio/wav", description="最多六秒的 16 kHz 单声道 PCM WAV"),
    responses((status=200, body=FollowAlongAssessment), (status=400), (status=401), (status=403), (status=404), (status=409), (status=413), (status=429), (status=503)))]
pub(crate) async fn class_remedy_assess(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(HeaderMap, Json<FollowAlongAssessment>), AppError> {
    let FollowAlongWav(wav) = FollowAlongWav::parse(&headers, body)?;
    Ok(private(
        service::assess_class(
            state,
            auth,
            service::AttemptPath {
                run,
                question,
                attempt,
            },
            wav,
            crate::teacher_classes::handler::assignment_v2(&headers),
            true,
        )
        .await?,
    ))
}

#[utoipa::path(delete, path="/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/follow-along/attempts/{attempt_id}", tag="teacher-classes",
    params(("work_id"=Uuid, Path), ("remedy_id"=Uuid, Path), ("attempt_id"=Uuid, Path)), security(("bearer_auth"=[])),
    responses((status=204), (status=401), (status=403), (status=404), (status=409)))]
pub(crate) async fn class_remedy_cancel(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((run, question, attempt)): ApiPath<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    service::cancel_class(
        &state,
        &auth,
        service::AttemptPath {
            run,
            question,
            attempt,
        },
        crate::teacher_classes::handler::assignment_v2(&headers),
        true,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
