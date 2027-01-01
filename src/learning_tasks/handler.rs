use super::{dto::*, service};
use crate::{
    api::{ApiJson, ApiPath, ApiQuery},
    auth::extract::AuthUser,
    error::AppError,
    state::AppState,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    routing::{get, post},
};
use uuid::Uuid;
pub fn router() -> Router<AppState> {
    Router::new()
        .merge(super::plans::handler::router())
        .route(
            "/api/v1/me/wordlists/{id}/learning-progress",
            get(super::progress::wordlist_progress),
        )
        .route("/api/v1/me/coins/learning-rewards", get(reward_day))
        .route("/api/v1/me/learning-tasks/preview", post(preview))
        .route("/api/v1/me/learning-tasks", get(list).post(create))
        .route("/api/v1/me/learning-tasks/{id}", get(detail).patch(rename))
        .route("/api/v1/me/learning-tasks/{id}/archive", post(archive))
        .route(
            "/api/v1/me/learning-tasks/{id}/runs",
            get(history).post(start),
        )
        .route("/api/v1/me/learning-runs/{id}", get(get_run))
        .route(
            "/api/v1/me/learning-runs/{id}/phases/{phase_id}/continue",
            post(continue_phase),
        )
        .route(
            "/api/v1/me/learning-runs/{id}/questions",
            get(get_questions),
        )
        .route("/api/v1/me/learning-runs/{id}/answers", post(answer))
        .route(
            "/api/v1/me/learning-runs/{id}/remedies/next",
            post(super::skills::remedies::next),
        )
        .route(
            "/api/v1/me/learning-runs/{id}/remedies/{remedy_id}/answers",
            post(super::skills::remedies::submit),
        )
        .route(
            "/api/v1/me/learning-runs/{id}/remedies/{remedy_id}/translation",
            post(super::translation::steps::remedy::submit).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/v1/me/learning-runs/{id}/questions/{question_id}/choice-explanation",
            get(super::choice_explanation::read),
        )
        .route(
            "/api/v1/me/learning-runs/{id}/questions/{question_id}/translation",
            post(super::translation::submit).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/v1/me/learning-runs/{id}/questions/{question_id}/handwriting",
            post(super::handwriting::recognize).layer(DefaultBodyLimit::max(192 * 1024)),
        )
        .route(
            "/api/v1/me/learning-runs/{id}/questions/{question_id}/audio",
            get(super::audio::read),
        )
}
#[utoipa::path(get,path="/api/v1/me/coins/learning-rewards",tag="learning_tasks",security(("bearer_auth"=[])),params(LearningRewardQuery),responses((status=200,description="本人业务日奖励",body=LearningRewardDay),(status=400,description="日期无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=409,description="需要学习设置")))]
pub async fn reward_day(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<LearningRewardQuery>,
) -> Result<Json<LearningRewardDay>, AppError> {
    Ok(Json(super::rewards::day(&state.pool, &auth, query).await?))
}
#[utoipa::path(post,path="/api/v1/me/learning-tasks/preview",tag="learning_tasks",security(("bearer_auth"=[])),request_body=PreviewLearningTask,responses((status=200,description="本人学习事实",body=LearningPreview),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn preview(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<PreviewLearningTask>,
) -> Result<Json<LearningPreview>, AppError> {
    Ok(Json(service::preview(&state.pool, &auth, input).await?))
}
#[utoipa::path(post,path="/api/v1/me/learning-tasks",tag="learning_tasks",security(("bearer_auth"=[])),request_body=CreateLearningTask,responses((status=200,description="本人学习事实",body=LearningTask),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<CreateLearningTask>,
) -> Result<Json<LearningTask>, AppError> {
    Ok(Json(service::create(&state.pool, &auth, input).await?))
}
#[utoipa::path(get,path="/api/v1/me/learning-tasks",tag="learning_tasks",security(("bearer_auth"=[])),params(LearningPageQuery),responses((status=200,description="本人学习事实",body=LearningTaskPage),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<LearningPageQuery>,
) -> Result<Json<LearningTaskPage>, AppError> {
    Ok(Json(service::list(&state.pool, &auth, query).await?))
}
#[utoipa::path(get,path="/api/v1/me/learning-tasks/{id}",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),responses((status=200,description="本人学习事实",body=LearningTaskDetail),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn detail(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<LearningTaskDetail>, AppError> {
    super::plans::require_legacy(&state.pool, &auth, Some(id)).await?;
    Ok(Json(service::detail(&state.pool, &auth, id).await?))
}
#[utoipa::path(patch,path="/api/v1/me/learning-tasks/{id}",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=RenameLearningTask,responses((status=200,description="本人学习事实",body=LearningTask),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn rename(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<RenameLearningTask>,
) -> Result<Json<LearningTask>, AppError> {
    super::plans::require_legacy(&state.pool, &auth, Some(id)).await?;
    Ok(Json(service::rename(&state.pool, &auth, id, input).await?))
}
#[utoipa::path(post,path="/api/v1/me/learning-tasks/{id}/archive",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=ArchiveLearningTask,responses((status=200,description="本人学习事实",body=LearningTask),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn archive(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ArchiveLearningTask>,
) -> Result<Json<LearningTask>, AppError> {
    super::plans::require_legacy(&state.pool, &auth, Some(id)).await?;
    Ok(Json(service::archive(&state.pool, &auth, id, input).await?))
}
#[utoipa::path(post,path="/api/v1/me/learning-tasks/{id}/runs",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=StartLearningRun,responses((status=200,description="本人学习事实",body=LearningRun),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn start(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<StartLearningRun>,
) -> Result<Json<LearningRun>, AppError> {
    super::plans::require_legacy(&state.pool, &auth, Some(id)).await?;
    Ok(Json(service::start(&state.pool, &auth, id, input).await?))
}
#[utoipa::path(get,path="/api/v1/me/learning-tasks/{id}/runs",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path),LearningPageQuery),responses((status=200,description="本人学习事实",body=LearningRunPage),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn history(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<LearningPageQuery>,
) -> Result<Json<LearningRunPage>, AppError> {
    super::plans::require_legacy(&state.pool, &auth, Some(id)).await?;
    Ok(Json(service::history(&state.pool, &auth, id, query).await?))
}
#[utoipa::path(get,path="/api/v1/me/learning-runs/{id}",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),responses((status=200,description="本人学习事实",body=LearningRun),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约")))]
pub async fn get_run(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<LearningRun>, AppError> {
    Ok(Json(service::get_run(&state.pool, &auth, id).await?))
}
#[utoipa::path(post,path="/api/v1/me/learning-runs/{id}/phases/{phase_id}/continue",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("phase_id"=Uuid,Path)),responses((status=200,description="进入下一题型阶段",body=LearningRun),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="阶段不存在"),(status=409,description="阶段尚未完成或请求冲突"),(status=422,description="JSON不符合契约")))]
pub async fn continue_phase(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, phase_id)): ApiPath<(Uuid, Uuid)>,
) -> Result<Json<LearningRun>, AppError> {
    Ok(Json(
        service::continue_phase(
            &state.pool,
            &auth,
            id,
            phase_id,
            state.invitation_reward_amount.is_some(),
        )
        .await?,
    ))
}
#[utoipa::path(get,path="/api/v1/me/learning-runs/{id}/questions",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path),LearningPageQuery,("x-tsz-learning-capabilities"=Option<String>, Header,description="run-page-v1 可同时接收当前练习进度")),responses((status=200,description="本人学习事实",body=LearningQuestionPageResponse),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约"),(status=503,description="判分与题页队列繁忙（service_unavailable），请稍后重试")))]
pub async fn get_questions(
    headers: axum::http::HeaderMap,
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<LearningPageQuery>,
) -> Result<Json<LearningQuestionPageResponse>, AppError> {
    let include_run = super::plans::handler::has_capability(&headers, "run-page-v1");
    let mut page = service::get_questions_with_cache(
        &state.pool,
        &auth,
        id,
        query,
        include_run,
        Some(&state.choice_preview_cache.fingerprints),
    )
    .await?;
    super::presentation::for_client(&mut page.items, &headers);
    Ok(Json(page))
}
#[utoipa::path(post,path="/api/v1/me/learning-runs/{id}/answers",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=SubmitLearningAnswer,responses((status=200,description="本人学习事实",body=LearningAnswerReceipt),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、轮次或来源冲突"),(status=422,description="JSON不符合契约"),(status=503,description="判分与题页队列繁忙（service_unavailable），请稍后重试")))]
pub async fn answer(
    headers: axum::http::HeaderMap,
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<SubmitLearningAnswer>,
) -> Result<Json<LearningAnswerReceipt>, AppError> {
    let mut receipt = service::answers::answer_with_cache(
        &state.pool,
        &auth,
        id,
        input,
        (
            state.invitation_reward_amount.is_some(),
            state.learning_memory_enabled,
            state.multiselect_review_enabled && state.vocabulary_agent.is_some(),
        ),
        Some(&state.choice_preview_cache.fingerprints),
    )
    .await?;
    if !super::presentation::capable(&headers) {
        super::presentation::legacy(&mut receipt.question);
    }
    Ok(Json(receipt))
}
