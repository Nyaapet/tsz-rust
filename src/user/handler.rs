use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    api::ApiJson,
    auth::{
        extract::{AuthUser, SessionUser},
        handler::{UserProfile, load_user_profile},
    },
    error::{AppError, ErrorCode},
    state::AppState,
    user::{
        model::{DisplayName, EnglishVariant, LearningSettings, UserRole, UserStatus},
        repository::{LearningSettingsWrite, SaveLearningSettingsError, UserError, UserRepository},
        service::UserService,
    },
};

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateProfileRequest {
    #[schema(example = "新昵称")]
    pub display_name: String,
}

#[derive(Serialize, ToSchema)]
pub struct UpdateProfileResponse {
    pub user: UserProfile,
}

#[utoipa::path(
    patch,
    path = "/api/v1/me",
    tag = "user",
    security(("bearer_auth" = [])),
    request_body = UpdateProfileRequest,
    responses(
        (status = 200, description = "本人昵称已保存", body = UpdateProfileResponse),
        (status = 403, description = "phone_binding_required：需先绑定手机号"),
        (status = 400, description = "昵称无效或 JSON 语法错误"),
        (status = 401, description = "Web 会话无效"),
        (status = 413, description = "请求体超过 2 KiB"),
        (status = 422, description = "请求体字段无效"),
        (status = 500, description = "服务内部错误；同昵称可安全重试"),
    )
)]
pub async fn update_profile(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(request): ApiJson<UpdateProfileRequest>,
) -> Result<Json<UpdateProfileResponse>, AppError> {
    let name = DisplayName::parse(&request.display_name).map_err(|error| {
        AppError::validation(
            ErrorCode::InvalidDisplayName,
            "display_name",
            error.to_string(),
        )
    })?;
    let user = UserService::new(UserRepository::new(state.pool.clone()))
        .update_display_name(auth.subject, auth.security_version, name)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::unauthorized(ErrorCode::InvalidToken, "invalid token"))?;
    let user = load_user_profile(&state, &user).await?;
    Ok(Json(UpdateProfileResponse { user }))
}

#[derive(Serialize, ToSchema)]
pub struct MeResponse {
    pub user: UserProfile,
    pub active_role: UserRole,
    #[schema(required = true)]
    pub learning_settings: Option<LearningSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub can_select_pre_a1: Option<bool>,
    pub onboarded: bool,
}

#[derive(Serialize, ToSchema)]
pub struct LearningSettingsResponse {
    pub learning_settings: LearningSettings,
    pub onboarded: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateLearningVariant {
    #[serde(deserialize_with = "crate::user::model::deserialize_string_enum")]
    pub english_variant: EnglishVariant,
}

#[utoipa::path(post, path = "/api/v1/me/learning-settings", tag = "user",
    security(("bearer_auth" = [])), request_body = LearningSettings,
    responses((status = 200, body = LearningSettingsResponse),
        (status = 401, description = "invalid_token"),
        (status = 403, description = "student or phone binding required"),
        (status = 409, description = "cefr_level_locked, learning_settings_already_initialized or pre_a1_unavailable"),
        (status = 422, description = "invalid request body")))]
pub async fn initialize_learning_settings(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(settings): ApiJson<LearningSettings>,
) -> Result<Json<LearningSettingsResponse>, AppError> {
    write_learning_settings(state, auth, LearningSettingsWrite::Initialize(settings)).await
}

#[utoipa::path(patch, path = "/api/v1/me/learning-settings", tag = "user",
    security(("bearer_auth" = [])), request_body = UpdateLearningVariant,
    responses((status = 200, body = LearningSettingsResponse),
        (status = 401, description = "invalid_token"),
        (status = 403, description = "student or phone binding required"),
        (status = 409, description = "learning_settings_required"),
        (status = 422, description = "invalid request body")))]
pub async fn update_learning_variant(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(settings): ApiJson<UpdateLearningVariant>,
) -> Result<Json<LearningSettingsResponse>, AppError> {
    write_learning_settings(
        state,
        auth,
        LearningSettingsWrite::UpdateVariant(settings.english_variant),
    )
    .await
}

#[utoipa::path(
    get,
    path = "/api/v1/me",
    tag = "user",
    security(("bearer_auth" = [])),
    responses(
        (status = 200, description = "当前用户和真实学习配置；未配置为 null", body = MeResponse),
        (status = 401, description = "Web 会话无效"),
        (status = 500, description = "服务内部错误"),
    )
)]
pub async fn me(
    State(state): State<AppState>,
    SessionUser(auth): SessionUser,
) -> Result<Json<MeResponse>, AppError> {
    let repository = UserRepository::new(state.pool.clone());
    let user = repository
        .get_by_id(&auth.subject)
        .await
        .map_err(|error| match error {
            UserError::NotFound => AppError::unauthorized(ErrorCode::InvalidToken, "invalid token"),
            other => AppError::internal(other),
        })?;
    if user.status != UserStatus::Active || user.security_version != auth.security_version {
        return Err(AppError::unauthorized(
            ErrorCode::InvalidToken,
            "invalid token",
        ));
    }
    let user = load_user_profile(&state, &user).await?;
    let student = user.roles.contains(&UserRole::Student);
    let learning_settings = if student {
        repository
            .learning_settings(auth.subject)
            .await
            .map_err(AppError::internal)?
    } else {
        None
    };
    let can_select_pre_a1 =
        if student && learning_settings.is_none() && state.learning_skills_enabled {
            let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
            let ready =
                crate::learning_tasks::plans::starter::admissible(&mut tx, auth.subject).await?;
            tx.commit().await.map_err(AppError::internal)?;
            ready
        } else {
            false
        };
    Ok(Json(MeResponse {
        can_select_pre_a1: can_select_pre_a1.then_some(true),
        active_role: user.active_role,
        user,
        onboarded: !student || learning_settings.is_some(),
        learning_settings,
    }))
}

#[utoipa::path(
    put,
    path = "/api/v1/me/learning-settings",
    tag = "user",
    security(("bearer_auth" = [])),
    request_body = LearningSettings,
    responses(
        (status = 200, description = "首次配置或修改英美偏好；难度首次保存后不可改，同载荷可重试", body = LearningSettingsResponse),
        (status = 400, description = "JSON 语法错误"),
        (status = 401, description = "Web 会话无效"),
        (status = 403, description = "没有学生身份，或 phone_binding_required：需先绑定手机号"),
        (status = 409, description = "cefr_level_locked：已保存难度不可修改，两项均不变"),
        (status = 413, description = "请求体超过 2 KiB"),
        (status = 422, description = "缺字段、非法枚举或额外字段"),
        (status = 500, description = "服务内部错误"),
    )
)]
pub async fn update_learning_settings(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(settings): ApiJson<LearningSettings>,
) -> Result<Json<LearningSettingsResponse>, AppError> {
    write_learning_settings(state, auth, LearningSettingsWrite::Legacy(settings)).await
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PromoteLevel {
    pub idempotency_key: uuid::Uuid,
    #[serde(deserialize_with = "crate::user::model::deserialize_string_enum")]
    pub target_level: PromotionTarget,
}
#[derive(Deserialize, ToSchema)]
pub enum PromotionTarget {
    A1,
}

#[utoipa::path(post,path="/api/v1/me/learning-settings/promote",tag="user",
 security(("bearer_auth"=[])),request_body=PromoteLevel,
 responses((status=200,body=LearningSettingsResponse),(status=401,description="invalid_token"),
 (status=403,description="student or phone binding required"),(status=409,description="cefr_level_locked or learning_settings_required"),
 (status=422,description="invalid request body")))]
pub async fn promote(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<PromoteLevel>,
) -> Result<Json<LearningSettingsResponse>, AppError> {
    write_learning_settings(
        state,
        auth,
        LearningSettingsWrite::Promote(input.idempotency_key),
    )
    .await
}

async fn write_learning_settings(
    state: AppState,
    auth: AuthUser,
    settings: LearningSettingsWrite,
) -> Result<Json<LearningSettingsResponse>, AppError> {
    let learning_settings = UserRepository::new(state.pool.clone())
        .write_learning_settings(
            auth.subject,
            auth.security_version,
            settings,
            state.learning_skills_enabled,
        )
        .await
        .map_err(|error| match error {
            SaveLearningSettingsError::Course(error) => error,
            SaveLearningSettingsError::InvalidSession => {
                AppError::unauthorized(ErrorCode::InvalidToken, "invalid token")
            }
            SaveLearningSettingsError::StudentRequired => AppError::forbidden(
                ErrorCode::Forbidden,
                "learning settings require a student profile",
            ),
            SaveLearningSettingsError::PreA1Unavailable => AppError::conflict(
                ErrorCode::PreA1Unavailable,
                Some("cefr_level"),
                "Pre-A1 is not available",
            ),
            SaveLearningSettingsError::LevelLocked => AppError::conflict(
                ErrorCode::CefrLevelLocked,
                Some("cefr_level"),
                "CEFR level cannot be changed after initial setup",
            ),
            SaveLearningSettingsError::AlreadyInitialized => AppError::conflict(
                ErrorCode::LearningSettingsAlreadyInitialized,
                None,
                "learning settings already initialized",
            ),
            SaveLearningSettingsError::SettingsRequired => AppError::conflict(
                ErrorCode::LearningSettingsRequired,
                None,
                "learning settings required",
            ),
            other => AppError::internal(other),
        })?;
    Ok(Json(LearningSettingsResponse {
        learning_settings,
        onboarded: true,
    }))
}
