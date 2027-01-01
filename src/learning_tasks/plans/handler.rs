use super::{dto::*, *};
use crate::{
    api::{ApiJson, ApiPath, ApiQuery},
    state::AppState,
};
use axum::{
    Json, Router,
    extract::State,
    http::HeaderMap,
    routing::{get, post},
};
fn present(mut plan: LearningPlan, headers: &HeaderMap) -> LearningPlan {
    if !crate::question_bank::learning::practice_config_capable(headers)
        && !mixed_follow_along_capable(headers)
        && !translation::capable(headers)
    {
        plan.question_types = None;
    }
    plan
}
fn require_follow_along(
    state: &AppState,
    headers: &HeaderMap,
    mode: Option<FollowAlongMode>,
) -> Result<(), AppError> {
    if mode.is_some() {
        if !mixed_follow_along_capable(headers) {
            return Err(conflict("请更新客户端后创建跟读任务"));
        }
        if state.follow_along_speech.is_none() {
            return Err(AppError::unavailable(
                crate::error::ErrorCode::SpeechProviderUnavailable,
                "语音评测暂不可用",
            ));
        }
    }
    Ok(())
}

fn require_translation(
    state: &AppState,
    headers: &HeaderMap,
    mode: Option<TranslationMode>,
) -> Result<(), AppError> {
    if mode.is_some() {
        if !translation::capable(headers) {
            return Err(conflict("请更新客户端后创建翻译任务"));
        }
        if state.translation_reviewer.is_none() {
            return Err(conflict("翻译评估暂不可用"));
        }
    }
    Ok(())
}

pub(in crate::learning_tasks) fn has_capability(headers: &HeaderMap, capability: &str) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|item| item.trim() == capability))
}

fn preview_for_client(
    mut preview: LearningPlanPreview,
    headers: &HeaderMap,
) -> LearningPlanPreview {
    if !has_capability(headers, "multiselect-diagnostics-v1") {
        for item in preview
            .choice
            .iter_mut()
            .flat_map(|c| &mut c.unavailable_items)
        {
            item.reason = match item.reason {
                ChoiceUnavailableReason::OverlappingCorrectOptions => {
                    ChoiceUnavailableReason::InsufficientCorrectOptions
                }
                ChoiceUnavailableReason::PreparingDistractors => {
                    ChoiceUnavailableReason::InsufficientDistractors
                }
                ref reason => reason.clone(),
            };
        }
        for row in preview.practice_readiness.iter_mut().flatten() {
            for reason in &mut row.reasons {
                *reason = match *reason {
                    PracticeReadinessReason::OverlappingCorrectOptions => {
                        PracticeReadinessReason::InsufficientCorrectOptions
                    }
                    PracticeReadinessReason::PreparingDistractors => {
                        PracticeReadinessReason::InsufficientDistractors
                    }
                    other => other,
                };
            }
            row.reasons.sort_unstable();
            row.reasons.dedup();
        }
    }
    preview
}

fn reuse_handwriting(headers: &HeaderMap) -> bool {
    super::super::handwriting::supported(headers)
        && headers
            .get("x-tsz-learning-capabilities")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .any(|item| item.trim() == "unified-spelling-v1")
            })
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/me/starter-course", get(super::starter::course))
        .route(
            "/api/v1/me/starter-course/practice",
            post(super::starter::practice),
        )
        .route("/api/v1/me/study-overview", get(study::overview))
        .route("/api/v1/me/study-tasks", get(study::tasks))
        .route("/api/v1/me/class-tasks/{id}", get(study::class_detail))
        .route("/api/v1/me/learning-plans/preview", post(preview))
        .route("/api/v1/me/learning-plans", get(list).post(create))
        .route("/api/v1/me/learning-plans/featured", get(featured))
        .route("/api/v1/me/learning-plans/{id}", get(detail).patch(rename))
        .route("/api/v1/me/learning-plans/{id}/archive", post(archive))
        .route(
            "/api/v1/me/learning-plans/{id}/runs",
            get(history).post(start),
        )
        .route(
            "/api/v1/me/learning-plans/{id}/cycles/preview",
            post(cycle_preview),
        )
        .route(
            "/api/v1/me/learning-plans/{id}/cycles",
            get(cycles).post(cycle_create),
        )
}
#[utoipa::path(post,path="/api/v1/me/learning-plans/preview",tag="learning_plans",security(("bearer_auth"=[])),request_body=PreviewLearningPlan,responses((status=200,description="学习计划",body=LearningPlanPreview),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约"),(status=503,description="跟读评测暂不可用")))]
pub async fn preview(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiJson(mut input): ApiJson<PreviewLearningPlan>,
) -> Result<Json<LearningPlanPreview>, AppError> {
    require_follow_along(&state, &headers, input.follow_along_mode)?;
    if let Some(config) = &mut input.skill_config {
        config.text = has_capability(&headers, "skill-text-v1");
        if config
            .question_types
            .contains(&skills::SkillKind::Dictation)
            && !skills::dictation_enabled(&state, &headers).await?
        {
            return Err(conflict("听写尚未启用或没有可用材料"));
        }
        if config
            .question_types
            .contains(&skills::SkillKind::FollowAlong)
            && !mixed_follow_along_capable(&headers)
        {
            return Err(conflict("跟读能力尚未启用"));
        }
    }
    require_translation(&state, &headers, input.translation_mode)?;
    crate::question_bank::learning::require_strict(&headers, input.choice_policy.as_deref())?;
    crate::question_bank::learning::require_capability(&headers, input.question_type.as_deref())?;
    crate::question_bank::learning::require_wordlist_capability(
        &headers,
        input.question_type.as_deref(),
    )?;
    super::super::mastery::require(&headers, input.practice_mode.as_deref())?;
    if input.practice_mode.as_deref() == Some(super::super::skills::MODE)
        && !state.learning_skills_enabled
    {
        return Err(conflict("考点练习尚未启用"));
    }
    super::super::handwriting::require_service(&state, input.question_type.as_deref())?;
    Ok(Json(preview_for_client(
        super::preview_with_handwriting(
            &state.pool,
            &auth,
            input,
            reuse_handwriting(&headers),
            has_capability(&headers, "practice-readiness-v1"),
            state.multiselect_review_enabled && state.vocabulary_agent.is_some(),
            Some(&state.choice_preview_cache),
        )
        .await?,
        &headers,
    )))
}
#[utoipa::path(post,path="/api/v1/me/learning-plans",tag="learning_plans",security(("bearer_auth"=[])),request_body=CreateLearningPlan,responses((status=200,description="学习计划",body=LearningPlan),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约"),(status=503,description="跟读评测暂不可用")))]
pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiJson(mut input): ApiJson<CreateLearningPlan>,
) -> Result<Json<LearningPlan>, AppError> {
    if input.reuse_active && !crate::question_bank::learning::practice_config_capable(&headers) {
        return Err(crate::learning_tasks::repository::conflict(
            "请更新客户端后使用词表续练",
        ));
    }
    require_follow_along(&state, &headers, input.follow_along_mode)?;
    if let Some(config) = &mut input.skill_config {
        config.text = has_capability(&headers, "skill-text-v1");
        if config
            .question_types
            .contains(&skills::SkillKind::Dictation)
            && !skills::dictation_enabled(&state, &headers).await?
        {
            return Err(conflict("听写尚未启用或没有可用材料"));
        }
        if config
            .question_types
            .contains(&skills::SkillKind::FollowAlong)
            && !mixed_follow_along_capable(&headers)
        {
            return Err(conflict("跟读能力尚未启用"));
        }
    }
    require_translation(&state, &headers, input.translation_mode)?;
    crate::question_bank::learning::require_strict(&headers, input.choice_policy.as_deref())?;
    crate::question_bank::learning::require_capability(&headers, input.question_type.as_deref())?;
    crate::question_bank::learning::require_wordlist_capability(
        &headers,
        input.question_type.as_deref(),
    )?;
    super::super::mastery::require(&headers, input.practice_mode.as_deref())?;
    if input.practice_mode.as_deref() == Some(super::super::skills::MODE)
        && !state.learning_skills_enabled
    {
        return Err(conflict("考点练习尚未启用"));
    }
    super::super::handwriting::require_service(&state, input.question_type.as_deref())?;
    Ok(Json(present(
        super::create_with_cache(
            &state.pool,
            &auth,
            input,
            reuse_handwriting(&headers),
            Some(&state.choice_preview_cache),
        )
        .await?,
        &headers,
    )))
}
#[utoipa::path(get,path="/api/v1/me/learning-plans",tag="learning_plans",security(("bearer_auth"=[])),params(LearningPageQuery),responses((status=200,description="学习计划",body=LearningPlanPage),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<LearningPageQuery>,
) -> Result<Json<LearningPlanPage>, AppError> {
    let mut page = super::list(&state.pool, &auth, query, plan_filter(&headers)).await?;
    page.items = page
        .items
        .into_iter()
        .map(|p| present(p, &headers))
        .collect();
    Ok(Json(page))
}

#[utoipa::path(get, path="/api/v1/me/learning-plans/featured", tag="learning_plans",
    security(("bearer_auth"=[])),
    responses((status=200,description="最近 20 个可见活跃计划中首个可练计划，否则取最新计划，空列表返回 null",body=FeaturedLearningPlan),
    (status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=409,description="请先完成学习设置")))]
pub async fn featured(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> Result<Json<FeaturedLearningPlan>, AppError> {
    let plan = queries::featured(&state.pool, &auth, plan_filter(&headers)).await?;
    Ok(Json(FeaturedLearningPlan {
        plan: plan.map(Into::into),
    }))
}

pub(super) fn plan_filter(headers: &HeaderMap) -> PlanFilter {
    use crate::question_bank::learning as choice;
    let unsupported: Vec<_> = [
        (choice::CHOICE, choice::capable(headers)),
        (choice::MULTI_SELECT, choice::structured_capable(headers)),
        (choice::FORM_SPELLING, choice::structured_capable(headers)),
        (
            choice::CHOICE_EN_TO_ZH,
            choice::meaning_choice_capable(headers),
        ),
        (
            super::super::handwriting::KIND,
            super::super::handwriting::supported(headers),
        ),
    ]
    .into_iter()
    .filter_map(|(kind, supported)| (!supported).then_some(kind))
    .collect();
    PlanFilter {
        unsupported_types: unsupported,
        include_adaptive: super::super::adaptive::capable(headers),
        include_text: has_capability(headers, "skill-text-v1"),
        include_skills: super::super::skills::capable(headers),
        include_mastery: super::super::mastery::capable(headers),
        include_configured: choice::practice_config_capable(headers),
        include_follow_along: mixed_follow_along_capable(headers),
        include_translation: translation::capable(headers),
    }
}
#[utoipa::path(get,path="/api/v1/me/learning-plans/{id}",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),responses((status=200,description="学习计划",body=LearningPlan),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn detail(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<LearningPlan>, AppError> {
    Ok(Json(present(
        super::detail(&state.pool, &auth, id).await?,
        &headers,
    )))
}
#[utoipa::path(patch,path="/api/v1/me/learning-plans/{id}",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=RenameLearningTask,responses((status=200,description="学习计划",body=LearningPlan),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn rename(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<RenameLearningTask>,
) -> Result<Json<LearningPlan>, AppError> {
    Ok(Json(present(
        super::rename(&state.pool, &auth, id, input).await?,
        &headers,
    )))
}
#[utoipa::path(post,path="/api/v1/me/learning-plans/{id}/archive",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=ArchiveLearningTask,responses((status=200,description="学习计划",body=LearningPlan),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn archive(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ArchiveLearningTask>,
) -> Result<Json<LearningPlan>, AppError> {
    Ok(Json(present(
        super::archive(&state.pool, &auth, id, input).await?,
        &headers,
    )))
}
#[utoipa::path(post,path="/api/v1/me/learning-plans/{id}/runs",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("x-tsz-learning-capabilities"=Option<String>, Header,description="start-page-v1 可接收首批可见题目；同时声明 first-window-v1 时普通首次掌握练习可返回 page_size=2 的第一页")),request_body=StartLearningRun,responses((status=200,description="学习练习与可选首批题目",body=StartLearningRunResponse),(status=429,description="开练人数较多（learning_start_busy），稍后用同一请求键重试",headers(("Retry-After"=u64, description="重试前至少等待秒数"))),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn start(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<StartLearningRun>,
) -> Result<Json<StartLearningRunResponse>, AppError> {
    let mut result = super::runs::start_with_cache(
        &state.pool,
        &auth,
        id,
        input,
        state.multiselect_review_enabled && state.vocabulary_agent.is_some(),
        Some(&state.choice_preview_cache),
        if !has_capability(&headers, "start-page-v1") {
            super::runs::StartPage::Omit
        } else if has_capability(&headers, "first-window-v1") {
            super::runs::StartPage::FirstWindow
        } else {
            super::runs::StartPage::Full
        },
    )
    .await?;
    // The questions route also checks run-specific list-scoped meanings.
    // For clients lacking that capability retain the original GET guard.
    if !has_capability(&headers, "wordlist-meanings-v1")
        && (result.run.question_type == crate::question_bank::learning::MULTI_SELECT
            || result.run.practice_mode.as_deref() == Some(skills::MODE))
    {
        result.initial_questions = None;
    }
    if let Some(page) = &mut result.initial_questions {
        super::super::presentation::for_client(&mut page.items, &headers);
    }
    Ok(Json(result))
}
#[utoipa::path(get,path="/api/v1/me/learning-plans/{id}/runs",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path),LearningPageQuery),responses((status=200,description="学习计划",body=LearningPlanRunPage),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn history(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<LearningPageQuery>,
) -> Result<Json<LearningPlanRunPage>, AppError> {
    Ok(Json(super::history(&state.pool, &auth, id, query).await?))
}
#[utoipa::path(post,path="/api/v1/me/learning-plans/{id}/cycles/preview",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=PreviewLearningCycle,responses((status=200,description="学习计划",body=LearningCyclePreview),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn cycle_preview(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<PreviewLearningCycle>,
) -> Result<Json<LearningCyclePreview>, AppError> {
    let mut cycle = super::cycle_preview(
        &state.pool,
        &auth,
        id,
        input,
        state.multiselect_review_enabled && state.vocabulary_agent.is_some(),
    )
    .await?;
    cycle.preview = preview_for_client(cycle.preview, &headers);
    Ok(Json(cycle))
}
#[utoipa::path(post,path="/api/v1/me/learning-plans/{id}/cycles",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=CreateLearningCycle,responses((status=200,description="学习计划",body=LearningCycle),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn cycle_create(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<CreateLearningCycle>,
) -> Result<Json<LearningCycle>, AppError> {
    Ok(Json(
        super::cycle_create(&state.pool, &auth, id, input).await?,
    ))
}
#[utoipa::path(get,path="/api/v1/me/learning-plans/{id}/cycles",tag="learning_plans",security(("bearer_auth"=[])),params(("id"=Uuid,Path),LearningPageQuery),responses((status=200,description="学习计划",body=LearningCyclePage),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、来源、预览或请求键冲突"),(status=422,description="JSON不符合契约")))]
pub async fn cycles(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<LearningPageQuery>,
) -> Result<Json<LearningCyclePage>, AppError> {
    Ok(Json(super::cycles(&state.pool, &auth, id, query).await?))
}
