use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    admin::{
        AdminAuth, AdminStatus,
        accounts::{
            AdminAccountAdminResponse, AdminAccountUserResponse, AdminAccountsRepository,
            AdminAccountsService, AdminListQueryParams, AdminUserListResponse,
            model::{AdminIdPath, AdminUserIdPath, UserListQueryParams},
            service::AdminAccountsServiceError,
        },
        authorization::require_super_admin,
        permissions,
    },
    api::{ApiJson, ApiPath, ApiQuery, ListQuery, PaginatedResponse, PaginationQuery},
    auth::handler::map_phone_error,
    error::{AppError, ErrorCode},
    otp::{model::Purpose, service::OtpServiceError},
    platform::Phone,
    state::AppState,
    user::{
        display_name::generate_display_name,
        model::{DisplayName, DisplayNameError, UserStatus},
        repository::UserRepository,
    },
};

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateAdminRequest {
    /// 待创建管理员的手机号。
    #[schema(example = "13800138000")]
    phone: String,
    /// 管理员昵称；不传时由系统自动生成。
    #[schema(example = "运营管理员")]
    display_name: Option<String>,
    /// `admin_create` 用途的短信验证码。
    #[schema(example = "123456")]
    code: String,
}

#[derive(Serialize, ToSchema)]
pub struct CreateAdminResponse {
    /// 创建完成的管理员公开信息。
    pub admin: AdminAccountAdminResponse,
    /// 仅在本次响应中返回的临时密码。
    #[schema(example = "g7MpQ2xV9rKe4sY8uW3n")]
    pub temporary_password: String,
}

/// POST /api/v1/admin/admins
/// 超级管理员生成普通管理员
#[utoipa::path(
    post,
    path = "/api/v1/admin/admins",
    tag = "admin-accounts",
    security(("bearer_auth" = [])),
    request_body = CreateAdminRequest,
    responses(
        (status = 201, description = "普通管理员创建成功，返回公开信息和一次性临时密码", body = CreateAdminResponse),
        (status = 400, description = "手机号、昵称或短信验证码非法"),
        (status = 401, description = "缺少/无效/过期 token，管理员不存在或账号被锁定"),
        (status = 403, description = "账号已禁用、必须先改密或不是超级管理员"),
        (status = 409, description = "手机号已被其他管理员使用"),
        (status = 500, description = "数据库、密码生成或密码哈希失败"),
        (status = 503, description = "管理员账号服务不可用"),
    )
)]
pub async fn create_admin(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(req): ApiJson<CreateAdminRequest>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_super_admin(&state, &auth).await?;

    // 2) 验证合法phone
    let phone = Phone::parse(&req.phone).map_err(map_phone_error)?;

    // 3) 如何display_name 不为空 则验证display_name
    let display_name = match &req.display_name {
        Some(display_name) => DisplayName::parse(display_name)
            .map_err(map_display_name_error)?
            .into_string(),
        // 自动系统帮生成一个
        _ => generate_display_name(),
    };

    state
        .otp_service
        .verify(admin.phone.as_str(), Purpose::AdminCreate, &req.code)
        .await
        .map_err(map_otp_verify_error)?;

    let admin_accounts_service =
        AdminAccountsService::new(AdminAccountsRepository::new(state.pool.clone()), None);
    let (new_admin, temporary_pwd) = admin_accounts_service
        .provision(admin.id, &admin.display_name, phone.as_str(), &display_name)
        .await
        .map_err(map_provision_err)?;

    Ok((
        StatusCode::CREATED,
        Json(CreateAdminResponse {
            admin: new_admin,
            temporary_password: temporary_pwd,
        }),
    ))
}

/// GET /api/v1/admin/admins
/// 查询管理员列表
#[utoipa::path(
    get,
    path = "/api/v1/admin/admins",
    tag = "admin-accounts",
    security(("bearer_auth" = [])),
    params(AdminListQueryParams, PaginationQuery),
    responses(
        (status = 200, description = "管理员列表查询成功", body = PaginatedResponse<AdminAccountAdminResponse>),
        (status = 400, description = "角色、分页或筛选参数非法"),
        (status = 401, description = "缺少/无效/过期 token，管理员不存在或账号被锁定"),
        (status = 403, description = "账号已禁用、必须先改密或不是超级管理员"),
        (status = 500, description = "数据库查询失败"),
    )
)]
pub async fn list_admins(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(filters): ApiQuery<AdminListQueryParams>,
    ApiQuery(pagination): ApiQuery<PaginationQuery>,
) -> Result<impl IntoResponse, AppError> {
    let query = ListQuery {
        filters,
        pagination,
    };

    require_super_admin(&state, &auth).await?;

    let service = AdminAccountsService::new(AdminAccountsRepository::new(state.pool.clone()), None);

    let response = service.admin_list(query).await.map_err(map_list_error)?;

    Ok((StatusCode::OK, Json(response)))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAdminRequest {
    pub display_name: String,
}

#[utoipa::path(
    patch,
    path = "/api/v1/admin/admins/{admin_id}",
    tag = "admin-accounts",
    security(("bearer_auth" = [])),
    params(AdminIdPath),
    request_body = UpdateAdminRequest,
    responses(
        (status = 200, description = "管理员资料已更新", body = AdminAccountAdminResponse),
        (status = 400, description = "路径参数或显示名称非法"),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "仅超级管理员可编辑普通管理员"),
        (status = 404, description = "管理员不存在"),
        (status = 422, description = "请求字段非法"),
        (status = 500, description = "数据库更新失败")
    )
)]
pub async fn update_admin(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(path): ApiPath<AdminIdPath>,
    ApiJson(req): ApiJson<UpdateAdminRequest>,
) -> Result<Json<AdminAccountAdminResponse>, AppError> {
    require_super_admin(&state, &auth).await?;
    let display_name = DisplayName::parse(&req.display_name)
        .map_err(map_display_name_error)?
        .into_string();
    let service = AdminAccountsService::new(AdminAccountsRepository::new(state.pool.clone()), None);
    let admin = service
        .update_display_name(&path.admin_id, &display_name)
        .await
        .map_err(|error| map_governance_error(error, "cannot edit a super admin"))?;
    Ok(Json(admin))
}

/// GET /api/v1/admin/users
/// 查询 C 端用户列表。
#[utoipa::path(
    get,
    path = "/api/v1/admin/users",
    tag = "admin-users",
    security(("bearer_auth" = [])),
    params(UserListQueryParams, PaginationQuery),
    responses(
        (status = 200, description = "用户列表查询成功", body = AdminUserListResponse),
        (status = 400, description = "角色、时间、分页或筛选参数非法"),
        (status = 401, description = "缺少/无效/过期 token，或管理员不存在"),
        (status = 403, description = "管理员账号已禁用或必须先改密"),
        (status = 500, description = "数据库查询失败"),
    )
)]
pub async fn list_users(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(filters): ApiQuery<UserListQueryParams>,
    ApiQuery(pagination): ApiQuery<PaginationQuery>,
) -> Result<impl IntoResponse, AppError> {
    let query = ListQuery {
        filters,
        pagination,
    };

    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("users.access")?;

    let response = user_service(&state)
        .user_list(query, &authorization, state.notification_hub.online_ids())
        .await
        .map_err(map_user_list_error)?;
    Ok((StatusCode::OK, Json(response)))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUserStatusRequest {
    /// 目标状态；枚举外的取值由 `ApiJson` 统一挡成 422 invalid_request_body。
    pub status: UserStatus,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUserRequest {
    /// 新昵称；校验规则与 C 端注册一致（trim、1–50 字符、禁 `<>`/控制符/Cf）。
    #[schema(example = "李雷")]
    pub display_name: String,
}

/// GET /api/v1/admin/users/{id}
///
/// 单个 C 端用户的 admin 视图，形状与列表条目逐字段一致；需要 users.access，
/// 完整联系方式另需 users.read_sensitive。
#[utoipa::path(
    get,
    path = "/api/v1/admin/users/{id}",
    tag = "admin-users",
    security(("bearer_auth" = [])),
    params(AdminUserIdPath),
    responses(
        (status = 200, description = "用户详情", body = AdminAccountUserResponse),
        (status = 400, description = "路径参数非法"),
        (status = 401, description = "缺少/无效/过期 token，或管理员不存在"),
        (status = 403, description = "管理员账号已禁用或必须先改密"),
        (status = 404, description = "用户不存在"),
        (status = 500, description = "数据库查询失败"),
    )
)]
pub async fn get_user(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(path): ApiPath<AdminUserIdPath>,
) -> Result<impl IntoResponse, AppError> {
    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("users.access")?;

    let user = user_service(&state)
        .user_detail(&path.id, &authorization)
        .await
        .map_err(map_user_error)?;

    Ok((StatusCode::OK, Json(user)))
}

/// 停用状态由登录、refresh 和受保护接口逐次核验。
#[utoipa::path(
    patch,
    path = "/api/v1/admin/users/{id}/status",
    tag = "admin-users",
    security(("bearer_auth" = [])),
    params(AdminUserIdPath),
    request_body = UpdateUserStatusRequest,
    responses(
        (status = 200, description = "状态已更新，返回更新后的用户", body = AdminAccountUserResponse),
        (status = 400, description = "路径参数非法"),
        (status = 401, description = "缺少/无效/过期 token，或管理员不存在"),
        (status = 403, description = "管理员账号已禁用、必须先改密，或缺少所需业务权限"),
        (status = 404, description = "用户不存在"),
        (status = 422, description = "请求体缺字段或 status 不在枚举内"),
        (status = 500, description = "数据库更新失败"),
    )
)]
pub async fn set_user_status(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(path): ApiPath<AdminUserIdPath>,
    ApiJson(req): ApiJson<UpdateUserStatusRequest>,
) -> Result<impl IntoResponse, AppError> {
    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("users.set_status")?;

    let user = user_service(&state)
        .set_user_status(auth.subject, &path.id, req.status)
        .await
        .map_err(map_user_error)?;

    Ok((StatusCode::OK, Json(user)))
}

/// PATCH /api/v1/admin/users/{id}
///
/// 有 users.edit 的管理员改 C 端用户昵称。**只有昵称可改**——手机/邮箱换绑、level、删号都是
/// 记录在案的非目标（user-mgmt-D1/D3/D4），请求体里没有这些字段即结构上杜绝。
#[utoipa::path(
    patch,
    path = "/api/v1/admin/users/{id}",
    tag = "admin-users",
    security(("bearer_auth" = [])),
    params(AdminUserIdPath),
    request_body = UpdateUserRequest,
    responses(
        (status = 200, description = "昵称已更新，返回更新后的用户", body = AdminAccountUserResponse),
        (status = 400, description = "路径参数或昵称非法"),
        (status = 401, description = "缺少/无效/过期 token，或管理员不存在"),
        (status = 403, description = "管理员账号已禁用、必须先改密，或缺少所需业务权限"),
        (status = 404, description = "用户不存在"),
        (status = 422, description = "请求体缺 display_name 字段"),
        (status = 500, description = "数据库更新失败"),
    )
)]
pub async fn update_user(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(path): ApiPath<AdminUserIdPath>,
    ApiJson(req): ApiJson<UpdateUserRequest>,
) -> Result<impl IntoResponse, AppError> {
    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("users.edit")?;

    let display_name = DisplayName::parse(&req.display_name).map_err(map_display_name_error)?;

    let user = user_service(&state)
        .set_user_display_name(auth.subject, &path.id, display_name.as_str())
        .await
        .map_err(map_user_error)?;

    Ok((StatusCode::OK, Json(user)))
}

/// POST /api/v1/admin/admins/create-code
/// 向当前超级管理员的数据库手机号发送创建管理员确认码。
#[utoipa::path(
    post,
    path = "/api/v1/admin/admins/create-code",
    tag = "admin-accounts",
    security(("bearer_auth" = [])),
    responses(
        (status = 202, description = "创建管理员验证码已发送至当前超级管理员手机号"),
        (status = 401, description = "缺少/无效/过期 token，管理员不存在或账号被锁定"),
        (status = 403, description = "账号已禁用、必须先改密或不是超级管理员"),
        (status = 429, description = "验证码请求过于频繁"),
        (status = 503, description = "验证码存储或短信服务不可用"),
    )
)]
pub async fn request_create_admin_code(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<StatusCode, AppError> {
    let admin = require_super_admin(&state, &auth).await?;

    state
        .otp_service
        .request(&admin.phone, Purpose::AdminCreate)
        .await
        .map_err(map_otp_request_error)?;

    Ok(StatusCode::ACCEPTED)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateAdminStatusRequest {
    /// 目标状态；枚举外的取值由 `ApiJson` 统一挡成 422 invalid_request_body。
    pub status: AdminStatus,
}

#[derive(Serialize, ToSchema)]
pub struct ResetAdminPasswordResponse {
    /// 仅在本次响应中返回的临时密码；目标管理员下次登录后必须改密。
    #[schema(example = "g7MpQ2xV9rKe4sY8uW3n")]
    pub temporary_password: String,
}

/// PATCH /api/v1/admin/admins/{admin_id}/status
///
/// 超级管理员启用/禁用普通管理员；禁用时原子撤销全部旧 access/refresh，重新启用不会恢复旧登录。
#[utoipa::path(
    patch,
    path = "/api/v1/admin/admins/{admin_id}/status",
    tag = "admin-accounts",
    security(("bearer_auth" = [])),
    params(AdminIdPath),
    request_body = UpdateAdminStatusRequest,
    responses(
        (status = 200, description = "状态已更新，返回更新后的管理员", body = AdminAccountAdminResponse),
        (status = 400, description = "路径参数非法"),
        (status = 401, description = "缺少/无效/过期 token，管理员不存在或账号被锁定"),
        (status = 403, description = "账号已禁用、必须先改密、不是超级管理员，或目标是超级管理员"),
        (status = 404, description = "目标管理员不存在"),
        (status = 422, description = "请求体缺字段或 status 不在枚举内"),
        (status = 500, description = "数据库更新失败"),
    )
)]
pub async fn set_admin_status(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(path): ApiPath<AdminIdPath>,
    ApiJson(req): ApiJson<UpdateAdminStatusRequest>,
) -> Result<impl IntoResponse, AppError> {
    require_super_admin(&state, &auth).await?;

    let service = AdminAccountsService::new(AdminAccountsRepository::new(state.pool.clone()), None);
    let admin = service
        .set_status(&path.admin_id, req.status)
        .await
        .map_err(|error| map_governance_error(error, "cannot change a super admin's status"))?;

    Ok((StatusCode::OK, Json(admin)))
}

/// POST /api/v1/admin/admins/{admin_id}/reset-password
///
/// 超级管理员重置普通管理员密码：踢掉目标全部会话并写入一次性临时密码，
/// 同时置 `must_change_password`——目标下次登录只能先改密。目标是超管一律 403
/// （含超管重置自己）。明文临时密码只随本次响应返回一次，不落库、不进日志。
#[utoipa::path(
    post,
    path = "/api/v1/admin/admins/{admin_id}/reset-password",
    tag = "admin-accounts",
    security(("bearer_auth" = [])),
    params(AdminIdPath),
    responses(
        (status = 200, description = "密码已重置，返回一次性临时密码", body = ResetAdminPasswordResponse),
        (status = 400, description = "路径参数非法"),
        (status = 401, description = "缺少/无效/过期 token，管理员不存在或账号被锁定"),
        (status = 403, description = "账号已禁用、必须先改密、不是超级管理员，或目标是超级管理员"),
        (status = 404, description = "目标管理员不存在"),
        (status = 500, description = "数据库、密码生成或密码哈希失败"),
    )
)]
pub async fn reset_admin_password(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> Result<impl IntoResponse, AppError> {
    require_super_admin(&state, &auth).await?;

    let service = AdminAccountsService::new(AdminAccountsRepository::new(state.pool.clone()), None);
    let temporary_password = service
        .reset_password(&path.admin_id)
        .await
        .map_err(|error| map_governance_error(error, "cannot reset a super admin"))?;

    Ok((
        StatusCode::OK,
        Json(ResetAdminPasswordResponse { temporary_password }),
    ))
}

fn map_otp_verify_error(error: OtpServiceError) -> AppError {
    match error {
        OtpServiceError::InvalidCode => {
            AppError::validation(ErrorCode::InvalidOtpCode, "code", "invalid code")
        }
        error @ OtpServiceError::Store(_) => {
            AppError::unavailable_with_source(ErrorCode::OtpUnavailable, "OTP unavailable", error)
        }
        OtpServiceError::Send(_) | OtpServiceError::RateLimited => {
            AppError::internal(anyhow::anyhow!("OTP verify returned an unexpected error"))
        }
    }
}

fn map_otp_request_error(error: OtpServiceError) -> AppError {
    match error {
        // 冷却期或每日发送次数超限
        OtpServiceError::RateLimited => {
            AppError::rate_limited(ErrorCode::OtpRateLimited, "too many requests")
        }

        // Redis 或短信服务不可用
        error @ (OtpServiceError::Store(_) | OtpServiceError::Send(_)) => {
            AppError::unavailable_with_source(ErrorCode::OtpUnavailable, "OTP unavailable", error)
        }

        // request() 不会产生 InvalidCode
        OtpServiceError::InvalidCode => AppError::internal(anyhow::anyhow!(
            "OTP request unexpectedly returned InvalidCode"
        )),
    }
}

fn map_list_error(error: AdminAccountsServiceError) -> AppError {
    match error {
        AdminAccountsServiceError::InvalidQuery(message) => {
            AppError::bad_request(ErrorCode::InvalidQuery, message)
        }
        other => AppError::internal(other),
    }
}

fn map_user_list_error(error: AdminAccountsServiceError) -> AppError {
    match error {
        AdminAccountsServiceError::Authorization(error) => error,
        other => map_list_error(other),
    }
}

/// C 端用户管理三条端点共用的装配点：这些端点都要读 users/user_roles。
fn user_service(state: &AppState) -> AdminAccountsService {
    AdminAccountsService::new(
        AdminAccountsRepository::new(state.pool.clone()),
        Some(UserRepository::new(state.pool.clone())),
    )
}

fn map_user_error(error: AdminAccountsServiceError) -> AppError {
    match error {
        AdminAccountsServiceError::Authorization(error) => error,
        AdminAccountsServiceError::UserNotFound => AppError::not_found("user not found"),
        other => AppError::internal(other),
    }
}

fn map_provision_err(err: AdminAccountsServiceError) -> AppError {
    match err {
        AdminAccountsServiceError::AlreadyExists => AppError::conflict(
            ErrorCode::PhoneAlreadyRegistered,
            Some("phone"),
            "phone already registered",
        ),
        other => AppError::internal(other),
    }
}

/// 治理端点共用的错误映射：`forbidden_message` 由端点各自给，因为「不能改超管状态」
/// 与「不能重置超管」是两句不同的文案（设计 §9），其余分支完全一致。
fn map_governance_error(
    error: AdminAccountsServiceError,
    forbidden_message: &'static str,
) -> AppError {
    match error {
        AdminAccountsServiceError::NotFound => AppError::not_found("admin not found"),
        AdminAccountsServiceError::SuperAdminProtected => {
            AppError::forbidden(ErrorCode::Forbidden, forbidden_message)
        }
        other => AppError::internal(other),
    }
}

fn map_display_name_error(error: DisplayNameError) -> AppError {
    AppError::validation(
        ErrorCode::InvalidDisplayName,
        "display_name",
        error.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PhoneError;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn phone_errors_keep_validation_response() {
        for (error, detail) in [
            (PhoneError::Empty, "phone is missing"),
            (PhoneError::Invalid, "invalid phone"),
        ] {
            let response = map_phone_error(error).into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], "invalid_phone");
            assert_eq!(body["field"], "phone");
            assert_eq!(body["detail"], detail);
        }
    }

    #[test]
    fn existing_phone_maps_to_http_409() {
        let response = map_provision_err(AdminAccountsServiceError::AlreadyExists).into_response();

        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn missing_target_maps_to_http_404() {
        let error = map_governance_error(AdminAccountsServiceError::NotFound, "unused");

        assert_eq!(error.status_code(), StatusCode::NOT_FOUND);
        assert_eq!(error.code(), ErrorCode::NotFound);
    }

    #[test]
    fn super_admin_target_maps_to_http_403_with_endpoint_message() {
        let error = map_governance_error(
            AdminAccountsServiceError::SuperAdminProtected,
            "cannot reset a super admin",
        );

        assert_eq!(error.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(error.code(), ErrorCode::Forbidden);
    }
}
