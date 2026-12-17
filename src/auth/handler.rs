use crate::{
    api::ApiJson,
    auth::{AUTH_MOUNT, REFRESH_TOKEN_COOKIE, extract::SessionUser},
    error::{AppError, ErrorCode},
    otp::{model::Purpose, service::OtpServiceError},
    platform::{Email, Password, PasswordError, Phone, PhoneError},
    session::{
        repository::RefreshTokenRepository,
        service::{SessionError, SessionService},
    },
    state::AppState,
    user::{
        model::{AccountDeletionChannel, SubjectError, User, UserRole, UserStatus},
        repository::{UserError, UserRepository},
        service::{LoginError, RegisterError, UserService, normalize_identifier},
    },
};
use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use axum_extra::extract::{
    CookieJar,
    cookie::{Cookie, SameSite},
};
use serde::{Deserialize, Serialize};
use time::Duration;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct LoginRequest {
    /// 登录标识：手机号或邮箱
    #[schema(example = "student@example.com")]
    pub identifier: String,
    #[schema(example = "P@ssw0rd!")]
    pub password: String,
}

#[derive(Serialize, ToSchema)]
pub struct LoginResponse {
    user: UserProfile,
    #[serde(flatten)]
    token: Token,
    /// refresh token 过期时间（Unix 秒，绝对时间戳，与落库那枚一致）
    #[schema(example = 1752566400)]
    refresh_token_expires_at: i64,
}

/// POST /api/v1/auth/login
#[utoipa::path(
    post,
    path = "/api/v1/auth/login",
    tag = "auth",
    request_body = LoginRequest,
    responses(
        (status = 200, description = "登录成功，返回用户信息与令牌", body = LoginResponse,
            headers(("Set-Cookie" = String,
                description = "refresh_token cookie（HttpOnly; SameSite=Lax; Path=/api/v1/auth; Max-Age=refresh TTL 秒）"))),
        (status = 401, description = "凭证无效（用户不存在或密码错误，不可区分）"),
        (status = 403, description = "账号被禁用"),
        (status = 429, description = "登录尝试过多（login_rate_limited）", body = crate::error::ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "限流窗口剩余秒数，至少 1 秒"))),
        (status = 503, description = "登录限流服务不可用（login_unavailable）", body = crate::error::ProblemDetails,
            content_type = "application/problem+json"),
    )
)]
pub async fn login(
    State(state): State<AppState>,
    jar: CookieJar,
    peer: Option<axum::Extension<ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<LoginRequest>,
) -> Result<impl IntoResponse, AppError> {
    use super::login_throttle::{LoginThrottle, Outcome, source_ip};

    let throttle = LoginThrottle::new(state.redis.clone(), state.login_throttle_prefix.clone());
    let ip = source_ip(peer.map(|peer| peer.0.0), &headers);
    throttle.check_ip(&ip).await?;
    let identifier = normalize_identifier(&req.identifier)
        .map_err(|_| map_login_error(LoginError::IdentifierInvalid))?;
    let user = super::security::optional_user(&state, &identifier).await?;
    // 手机与邮箱属于同一账号时共享预算；未知标识仍预约同样的失败预算。
    let scope = user.as_ref().map_or_else(
        || format!("identifier:{identifier}"),
        |user| format!("user:{}", user.id),
    );
    let attempt = throttle.reserve(&scope).await?;
    let result = UserService::authenticate_resolved(user, &req.password).await;
    let outcome = match &result {
        Ok(_) => Outcome::Success,
        Err(LoginError::InvalidCredentials) => Outcome::Failure,
        Err(_) => Outcome::Unavailable,
    };
    // Redis 完成失败也不签发会话；成功只清账号失败，IP 预算和其他在途预约保留。
    throttle.finish(attempt, outcome).await?;
    let user = result.map_err(map_login_error)?;

    // 2) 查角色 + 发 token + 拼响应（与 login_otp 共用 build_login_response）

    let (jar, resp) = build_login_response(&state, user, jar).await?;

    Ok((jar, Json(resp)))
}

#[derive(Deserialize, ToSchema)]
pub struct LoginOtpRequest {
    /// 登录标识：手机号或邮箱
    #[schema(example = "13800138000")]
    pub identifier: String,
    /// 真实通道为 6 位，模拟通道临时使用 00000。
    #[schema(
        example = "123456",
        min_length = 5,
        max_length = 6,
        pattern = "^(00000|[0-9]{6})$"
    )]
    pub code: String,
}

/// POST /api/v1/auth/login-otp
#[utoipa::path(
    post,
    path = "/api/v1/auth/login-otp",
    tag = "auth",
    request_body = LoginOtpRequest,
    responses(
        (status = 200, description = "验证码登录成功，返回用户信息与令牌", body = LoginResponse,
            headers(("Set-Cookie" = String,
                description = "refresh_token cookie（HttpOnly; SameSite=Lax; Path=/api/v1/auth; Max-Age=refresh TTL 秒）"))),
        (status = 401, description = "验证码无效或已过期"),
        (status = 429, description = "请求过于频繁"),
    )
)]
pub async fn login_otp(
    State(state): State<AppState>,
    jar: CookieJar,
    ApiJson(req): ApiJson<LoginOtpRequest>,
) -> Result<impl IntoResponse, AppError> {
    // 1) 先验码——purpose 写死 Login，不接受客户端传入：
    //    否则持一枚 password_reset 码的人可显式指定 purpose，拿重置码换登录会话，
    //    绕过 purpose 隔离。请求体里多带的 purpose 字段会被 serde 直接忽略。
    let id = normalize_identifier(&req.identifier).map_err(|_| {
        AppError::validation(
            ErrorCode::InvalidIdentifier,
            "identifier",
            "invalid identifier",
        )
    })?;
    let user = super::security::optional_user(&state, &id).await?;
    let storage_target = super::security::login_scope(user.as_ref(), &id);
    state
        .otp_service
        .verify(&storage_target, Purpose::Login, &req.code)
        .await
        .map_err(map_login_otp_error)?;
    let user = user.ok_or_else(|| map_login_error(LoginError::InvalidCredentials))?;
    if user.status != UserStatus::Active {
        return Err(map_login_error(LoginError::AccountDisabled));
    }

    // 3) 查角色 + 发 token + 拼响应 + 发 refresh cookie（与 login 共用）
    let (jar, resp) = build_login_response(&state, user, jar).await?;
    Ok((jar, Json(resp)))
}

/// 联系方式恰好提供一种；验证码用途为 register。
#[derive(Deserialize, ToSchema)]
pub struct RegisterRequest {
    #[schema(example = "13800138000")]
    phone: Option<String>,
    /// 最终确认的邀请码；缺省不归因，注册后不可修改。
    #[schema(max_length = 16)]
    invite_code: Option<String>,
    #[schema(example = "student@example.com")]
    email: Option<String>,
    /// 15–128 个 Unicode 字符，区分大小写，支持符号与空格；拒绝弱密码和已知泄露密码。
    #[schema(min_length = 15, max_length = 128, example = "Violet!River7294Cloud")]
    password: String,
    /// 真实通道为 6 位，模拟通道临时使用 00000。
    #[schema(
        example = "123456",
        min_length = 5,
        max_length = 6,
        pattern = "^(00000|[0-9]{6})$"
    )]
    code: String,
}

/// POST /api/v1/auth/register
#[utoipa::path(
    post,
    path = "/api/v1/auth/register",
    tag = "auth",
    description = "验证手机或邮箱注册验证码并建立会话；注册成功无需再次调用登录接口。",
    request_body = RegisterRequest,
    responses(
        (status = 201, description = "注册成功并建立登录会话", body = LoginResponse,
            headers(("Set-Cookie" = String,
                description = "refresh_token cookie（HttpOnly; SameSite=Lax; Path=/api/v1/auth; Max-Age=refresh TTL 秒）"))),
        (status = 400, description = "联系方式须二选一且格式有效；密码须符合注册规则"),
        (status = 401, description = "注册验证码无效或已过期"),
        (status = 409, description = "手机号或邮箱已被占用"),
        (status = 429, description = "验证码校验请求过于频繁"),
        (status = 500, description = "数据库或令牌签发失败"),
        (status = 503, description = "密码哈希或验证码基础设施不可用"),
    )
)]

pub async fn register(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    ApiJson(payload): ApiJson<RegisterRequest>,
) -> Result<impl IntoResponse, AppError> {
    let (identifier, field) = match (payload.phone.as_deref(), payload.email.as_deref()) {
        (Some(phone), None) => (
            Phone::parse(phone).map_err(map_phone_error)?.into_string(),
            "phone",
        ),
        (None, Some(email)) => (
            Email::parse(email)
                .map_err(|_| {
                    AppError::validation(ErrorCode::InvalidEmail, "email", "invalid email")
                })?
                .into_string(),
            "email",
        ),
        _ => {
            return Err(AppError::bad_request(
                ErrorCode::InvalidIdentifier,
                "provide exactly one phone or email",
            ));
        }
    };

    let psd = Password::parse_for_subjects(&payload.password, &[&identifier])
        .map_err(map_password_error)?;

    let inviter =
        crate::invitations::service::resolve_code(&state.pool, payload.invite_code.as_deref())
            .await?;

    state
        .otp_service
        .verify(&identifier, Purpose::Register, &payload.code)
        .await
        .map_err(map_login_otp_error)?;

    // 4) 只有持有有效验证码的请求才执行昂贵的 Argon2id。
    let password_hash = psd.hash().await.map_err(|error| {
        AppError::unavailable_with_source(
            ErrorCode::PasswordHashUnavailable,
            "password hash unavailable",
            error,
        )
    })?;
    let service = UserService::new(UserRepository::new(state.pool.clone()));

    // 5) 邀请人锁 → 新用户/角色 → 邀请关系/奖励 → refresh，同事务提交。
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let inviter_eligible = match inviter {
        Some(id) => crate::invitations::service::lock_inviter_in(&mut tx, id).await?,
        None => false,
    };
    let user = service
        .register_verified_in(
            &mut tx,
            (field == "phone").then(|| identifier.clone()),
            (field == "email").then_some(identifier),
            password_hash,
            client_ip(&headers),
        )
        .await
        .map_err(|error| map_register_error(error, field))?;

    if let Some(inviter) = inviter {
        crate::invitations::service::record_registration_in(
            &mut tx,
            inviter,
            user.id,
            inviter_eligible,
            state.invitation_reward_amount,
        )
        .await?;
    }

    let profile = UserProfile {
        id: user.id,
        display_name: user.display_name.clone(),
        email: user.email.clone(),
        phone: user.phone.clone(),
        avatar_url: user.avatar_url.clone(),
        roles: vec![UserRole::Student],
        active_role: UserRole::Student,
    };
    let token = generate_token(&state, &user)
        .await
        .map_err(map_session_error)?;
    let refresh = session_service(&state)
        .issue_in(&mut tx, user.id)
        .await
        .map_err(map_session_error)?;

    tx.commit().await.map_err(AppError::internal)?;
    let jar = jar.add(refresh_cookie(refresh.plaintext, &state));
    let resp = LoginResponse {
        user: profile,
        token,
        refresh_token_expires_at: refresh.expires_at.timestamp(),
    };

    Ok((StatusCode::CREATED, jar, Json(resp)))
}

/// 取注册来源 IP。应用只在反向代理后面跑（见 docs/deployment.md §5）。优先读反代
///（nginx）注入的 `X-Real-IP`——直连 TCP 来源 `$remote_addr` 客户端无法控制；
/// 客户端自带的 `X-Forwarded-For` 最左段可被伪造，不能作为来源依据（issue #281）。
/// 解析成 `IpAddr` 再转回字符串，既挡住畸形值落库，也顺带归一化格式。
/// 没有可用头（或本地直连）时返回 None——注册照常成功，只是这行没有来源地址。
fn client_ip(headers: &HeaderMap) -> Option<String> {
    let candidate = headers
        .get("x-real-ip")
        .or_else(|| headers.get("x-forwarded-for"))?;
    let client = candidate.to_str().ok()?.rsplit(',').next()?.trim();
    client
        .parse::<std::net::IpAddr>()
        .ok()
        .map(|ip| ip.to_string())
}

/// 组装登录响应：查角色 + 签 access token（可失败、无副作用）→ 签发 refresh cookie
/// （唯一 DB 副作用，压轴）→ 拼响应。落库之前任何一步失败都零副作用、不留孤儿 refresh，
/// 与 `refresh_token` 的「rotate 压轴」同一模式。
/// `login` / `login_otp` 各自完成鉴权（密码 / OTP）后共用它，避免响应形状两处漂移。
async fn build_login_response(
    state: &AppState,
    user: User,
    jar: CookieJar,
) -> Result<(CookieJar, LoginResponse), AppError> {
    let profile = load_user_profile(state, &user).await?;
    let token = generate_token(state, &user)
        .await
        .map_err(map_session_error)?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let version = sqlx::query_scalar::<_, i64>(
        "SELECT security_version FROM users WHERE id = $1 AND status = 'active' FOR UPDATE",
    )
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if version != Some(user.security_version) {
        return Err(invalid_access_token());
    }
    crate::account_deletion::ensure_not_effective_in(&mut tx, user.id).await?;
    let refresh = session_service(state)
        .issue_in(&mut tx, user.id)
        .await
        .map_err(map_session_error)?;
    tx.commit().await.map_err(AppError::internal)?;
    let jar = jar.add(refresh_cookie(refresh.plaintext, state));

    Ok((
        jar,
        LoginResponse {
            user: profile,
            token,
            refresh_token_expires_at: refresh.expires_at.timestamp(),
        },
    ))
}

/// login / me 共用的 user 档案装配点：查角色 + 拼 `UserProfile`（可失败、无 DB 副作用）。
/// **唯一**构造点——将来 user 对象加字段（如 status/created_at，见契约 0.1 订正）只改这里，
/// login 响应里的 user 与 me 的响应形状才不会漂移。
pub(crate) async fn load_user_profile(
    state: &AppState,
    user: &User,
) -> Result<UserProfile, AppError> {
    let roles = UserRepository::new(state.pool.clone())
        .get_roles_by_user_id(&user.id)
        .await
        .map_err(map_user_error)?;

    Ok(UserProfile {
        id: user.id,
        display_name: user.display_name.clone(),
        email: user.email.clone(),
        phone: user.phone.clone(),
        avatar_url: user.avatar_url.clone(),
        roles,
        active_role: user.active_role(),
    })
}

#[derive(Serialize, ToSchema)]
pub struct Token {
    #[schema(example = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIwMTk4Zi4uLiJ9.sig")]
    access_token: String,
    /// access token 有效期（秒）
    #[schema(example = 900)]
    expires_in: i64,
}

async fn generate_token(state: &AppState, user: &User) -> Result<Token, SessionError> {
    // 1) 获取用户角色
    let role = user.active_role().as_str();
    // 2) 生成 access token
    let access_token = state
        .token_manager
        .generate_with_version(user.id, role, user.security_version)
        .map_err(SessionError::Signing)?;

    Ok(Token {
        access_token,
        expires_in: state.token_manager.ttl_seconds(),
    })
}

/// 域内统一的 `SessionService` 装配点——repo/ttl 接线只写一次，
/// 将来 service 加依赖（如 redis）只改这里。
fn session_service(state: &AppState) -> SessionService {
    SessionService::new(
        RefreshTokenRepository::new(state.pool.clone()),
        state.refresh_ttl,
    )
}

/// refresh cookie 的唯一构造点：安全属性（HttpOnly/SameSite/Path/Secure/Max-Age）全在这，
/// TTL 与 Secure 直接读 state，调用方无从传错。
fn refresh_cookie(token: String, state: &AppState) -> Cookie<'static> {
    Cookie::build((REFRESH_TOKEN_COOKIE, token))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path(AUTH_MOUNT)
        .secure(state.cookie_secure)
        .max_age(Duration::seconds(state.refresh_ttl.num_seconds()))
        .build()
}

#[derive(Serialize, ToSchema)]
pub struct RefreshResponse {
    #[serde(flatten)]
    token: Token,
    /// refresh token 过期时间（Unix 秒，绝对时间戳，与轮换出的新枚落库值一致）
    #[schema(example = 1752566400)]
    refresh_token_expires_at: i64,
}

/// POST /api/v1/auth/refresh
#[utoipa::path(
    post,
    path = "/api/v1/auth/refresh",
    tag = "auth",
    params(
        ("refresh_token" = String, Cookie,
            description = "登录时经 Set-Cookie 下发的 refresh token，浏览器自动携带（HttpOnly，手动调用需自带 Cookie 头）"),
        ("X-Refresh-Request-Id" = Option<Uuid>, Header, description = "随机 UUID v4；同一次刷新重试保留原键，可续接丢失的轮换响应"),
        ("X-Refresh-Current-Only" = Option<String>, Header, description = "v1：旧标签页恢复仅接受当前有效 Cookie 或同键后继；拒绝未知旧轮换，不撤销其他会话。必须同时提供请求键"),
    ),
    responses(
        (status = 200, description = "轮换成功，返回新 access token；新 refresh token 经 Set-Cookie 下发", body = RefreshResponse,
            headers(("Set-Cookie" = String, description = "轮换出的新 refresh_token cookie"))),
        (status = 401, description = "refresh token 缺失、无效、已过期或用户被禁用"),
        (status = 400, description = "刷新请求键无效"),
    )
)]
pub async fn refresh_token(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let request_id = crate::session::recovery::request_id(&headers)?;
    let current_only = crate::session::recovery::current_only(&headers, request_id)?;
    // 1） 拿refresh plaintext
    let refresh_plaintext = jar
        .get(REFRESH_TOKEN_COOKIE)
        .map(|c| c.value().to_owned())
        .ok_or_else(invalid_refresh_token)?;
    // 2) 先查用户id
    let user_id = session_service(&state)
        .peek_user_id(&refresh_plaintext)
        .await
        .map_err(map_session_error)?;

    // 3) 查用户
    let user_id = user_id.ok_or_else(invalid_refresh_token)?;
    let user = UserRepository::new(state.pool.clone())
        .get_by_id(&user_id)
        .await
        .map_err(|e| match e {
            UserError::NotFound => invalid_refresh_token(),
            _ => AppError::internal(e),
        })?;
    // 4) 查用户状态
    if user.status != UserStatus::Active {
        return Err(invalid_refresh_token());
    }

    // 5) 签发token
    let token = generate_token(&state, &user)
        .await
        .map_err(map_session_error)?;

    // 6） 用旧refresh token 换新refresh token
    let rotated_refresh = session_service(&state)
        .rotate_with_request(&refresh_plaintext, request_id, current_only)
        .await
        .map_err(map_session_error)?;

    // 7) 下发新refresh token
    let jar = jar.add(refresh_cookie(rotated_refresh.refresh.plaintext, &state));

    // 8) 返回响应
    Ok((
        jar,
        [("x-refresh-recovery", "v1")],
        Json(RefreshResponse {
            token,
            refresh_token_expires_at: rotated_refresh.refresh.expires_at.timestamp(),
        }),
    ))
}

#[utoipa::path(head, path = "/api/v1/auth/refresh", tag = "auth", responses(
    (status = 204, description = "支持同键刷新恢复和安全恢复旧标签页，不消费会话", headers(("X-Refresh-Recovery" = String, description = "v1"), ("X-Refresh-Current-Only" = String, description = "v1")))
))]
pub async fn refresh_recovery() -> impl IntoResponse {
    (
        StatusCode::NO_CONTENT,
        [
            ("x-refresh-recovery", "v1"),
            ("x-refresh-current-only", "v1"),
        ],
    )
}

/// POST /api/v1/auth/logout
#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    tag = "auth",
    params(
        ("refresh_token" = Option<String>, Cookie,
            description = "要吊销的 refresh token；缺失时仍 204（幂等）"),
    ),
    responses(
        (status = 204, description = "登出成功（幂等，无失败分支）；带 cookie 时附清除 Set-Cookie",
            headers(("Set-Cookie" = String, description = "清除 refresh_token 的 cookie（Max-Age=0）"))),
    )
)]
pub async fn logout(
    State(state): State<AppState>,
    jar: CookieJar,
) -> Result<impl IntoResponse, AppError> {
    // 幂等登出(对齐 RFC 7009 语义):cookie 缺失 = 已处于登出态,目标已达成。
    // 有枚就吊销;无论有没有,都下发清除 cookie 并返回 204。
    if let Some(cookie) = jar.get(REFRESH_TOKEN_COOKIE) {
        session_service(&state)
            .logout(cookie.value())
            .await
            .map_err(map_session_error)?;
    }

    let jar = jar.remove(clean_refresh_token_cookie());
    Ok((jar, StatusCode::NO_CONTENT))
}

#[derive(Deserialize, ToSchema)]
pub struct AccountDeletionCodeRequest {
    /// 必须是当前账号已经持有且可用的联系方式渠道。
    pub channel: AccountDeletionChannel,
}

#[derive(Deserialize, ToSchema)]
pub struct ConfirmAccountDeletionRequest {
    pub channel: AccountDeletionChannel,
    /// 仅接受以 account_deletion purpose 签发到本人所选联系方式的验证码。
    #[schema(example = "123456")]
    pub code: String,
}

/// POST /api/v1/auth/account/deletion-code
#[utoipa::path(
    post,
    path = "/api/v1/auth/account/deletion-code",
    tag = "auth",
    security(("bearer_auth" = [])),
    request_body = AccountDeletionCodeRequest,
    responses(
        (status = 202, description = "注销验证码发送请求已受理"),
        (status = 400, description = "JSON 语法错误"),
        (status = 401, description = "access token 无效、过期或账号已不存在"),
        (status = 409, description = "当前账号没有所选渠道的联系方式"),
        (status = 422, description = "请求体或渠道值不合法"),
        (status = 429, description = "请求过于频繁"),
        (status = 500, description = "数据库内部错误"),
        (status = 503, description = "验证码基础设施不可用"),
    )
)]
pub async fn request_account_deletion_code(
    State(state): State<AppState>,
    SessionUser(user): SessionUser,
    ApiJson(payload): ApiJson<AccountDeletionCodeRequest>,
) -> Result<StatusCode, AppError> {
    let service = UserService::new(UserRepository::new(state.pool.clone()));
    let target = service
        .account_deletion_target(user.subject, payload.channel)
        .await
        .map_err(map_account_deletion_target_error)?;
    state
        .otp_service
        .request(&target, Purpose::AccountDeletion)
        .await
        .map_err(map_account_deletion_otp_error)?;
    Ok(StatusCode::ACCEPTED)
}

/// Legacy clients must upgrade; never consume OTP or delete an account here.
#[utoipa::path(delete,path="/api/v1/auth/account",tag="auth",security(("bearer_auth"=[])),request_body=ConfirmAccountDeletionRequest,responses((status=409,description="请升级客户端并使用72小时注销申请接口"),(status=401,description="会话无效")))]
pub async fn confirm_account_deletion(_user: SessionUser) -> Result<StatusCode, AppError> {
    Err(AppError::conflict(
        ErrorCode::AccountDeletionUpgradeRequired,
        None,
        "use the account deletion request flow",
    ))
}

/// `jar.remove` 按「名字 + Path」生成删除 cookie（Max-Age=0 由它自己设），
/// 只需这两项与下发时一致；Path 不匹配则浏览器视为另一枚 cookie，清不掉。
pub(super) fn clean_refresh_token_cookie() -> Cookie<'static> {
    Cookie::build(REFRESH_TOKEN_COOKIE).path(AUTH_MOUNT).build()
}

#[derive(Serialize, ToSchema)]
pub struct UserProfile {
    #[schema(example = "0198f2a1-3b4c-7d5e-8f90-1a2b3c4d5e6f")]
    pub id: Uuid,
    #[schema(example = "同学1234")]
    pub display_name: String,
    #[schema(example = "student@example.com")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[schema(example = "13800138000")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    /// 无头像时为空字符串。
    #[schema(example = "")]
    pub avatar_url: String,
    pub roles: Vec<UserRole>,
    pub active_role: UserRole,
}

/// GET /api/v1/auth/me
#[utoipa::path(
    get,
    path = "/api/v1/auth/me",
    tag = "auth",
    security(("bearer_auth" = [])),
    responses(
        (status = 200, description = "当前登录用户信息", body = UserProfile),
        (status = 401, description = "未认证 / token 无效或过期"),
    )
)]
pub async fn me(
    State(state): State<AppState>,
    SessionUser(user): SessionUser,
) -> Result<impl IntoResponse, AppError> {
    let user = UserRepository::new(state.pool.clone())
        .get_by_id(&user.subject)
        .await
        .map_err(map_user_error)?;

    if user.status != UserStatus::Active {
        return Err(AppError::unauthorized(
            ErrorCode::AccountDisabled,
            "user is not active",
        ));
    }

    let profile = load_user_profile(&state, &user).await?;

    Ok((StatusCode::OK, Json(profile)))
}

fn map_login_otp_error(err: OtpServiceError) -> AppError {
    match err {
        OtpServiceError::InvalidCode => {
            AppError::unauthorized(ErrorCode::InvalidOtpCode, "invalid code")
        }
        OtpServiceError::RateLimited => {
            AppError::rate_limited(ErrorCode::OtpRateLimited, "too many requests")
        }
        error @ (OtpServiceError::Store(_) | OtpServiceError::Send(_)) => {
            AppError::unavailable_with_source(ErrorCode::OtpUnavailable, "OTP unavailable", error)
        }
    }
}

fn map_account_deletion_target_error(err: UserError) -> AppError {
    match err {
        UserError::MissingSubject => AppError::conflict(
            ErrorCode::AccountDeletionChannelUnavailable,
            Some("channel"),
            "selected channel is unavailable",
        ),
        UserError::NotFound => invalid_access_token(),
        other => AppError::internal(other),
    }
}

pub(crate) fn map_account_deletion_otp_error(err: OtpServiceError) -> AppError {
    match err {
        OtpServiceError::InvalidCode => AppError::unauthorized(
            ErrorCode::InvalidAccountDeletionCode,
            "invalid account deletion code",
        ),
        OtpServiceError::RateLimited => {
            AppError::rate_limited(ErrorCode::OtpRateLimited, "too many requests")
        }
        error @ (OtpServiceError::Store(_) | OtpServiceError::Send(_)) => {
            AppError::unavailable_with_source(ErrorCode::OtpUnavailable, "OTP unavailable", error)
        }
    }
}

fn map_user_error(err: UserError) -> AppError {
    match err {
        UserError::NotFound => AppError::unauthorized(ErrorCode::UserNotFound, "user not found"),
        _ => AppError::internal(err),
    }
}

fn map_session_error(err: SessionError) -> AppError {
    match err {
        SessionError::InvalidRefreshToken => invalid_refresh_token(),
        SessionError::Repository(e) => AppError::internal(e),
        SessionError::Signing(e) => AppError::internal(e),
    }
}

fn map_login_error(err: LoginError) -> AppError {
    match err {
        // 用户不存在 / 密码错 —— 统一 401，不可区分（安全铁律）
        LoginError::InvalidCredentials => {
            AppError::unauthorized(ErrorCode::InvalidCredentials, "invalid credentials")
        }
        // 账号被禁：密码已验证后才可能到这，可如实告知
        LoginError::AccountDisabled => AppError::forbidden(ErrorCode::AccountDisabled, "forbidden"),
        LoginError::IdentifierInvalid => AppError::validation(
            ErrorCode::InvalidIdentifier,
            "identifier",
            "identifier is invalid",
        ),
        // 仓储错 → 500，隐藏 cause
        LoginError::Repository(e) => AppError::internal(e),
    }
}

fn map_register_error(err: RegisterError, field: &'static str) -> AppError {
    match err {
        // 手机 / 邮箱 已被占用
        RegisterError::Register(SubjectError::UserAlreadyExists) => AppError::conflict(
            ErrorCode::UserAlreadyExists,
            Some(field),
            "user already exists",
        ),
        // 手机号 / 邮箱 格式为空
        RegisterError::Register(SubjectError::PhoneOrEmailMissing) => AppError::validation(
            ErrorCode::InvalidIdentifier,
            "phone",
            "phone or email is missing",
        ),
        // 其余 SubjectError 错误
        RegisterError::Register(_) => {
            AppError::bad_request(ErrorCode::InvalidIdentifier, "invalid subject")
        }
        RegisterError::Phone(error) => map_phone_error(error),
        RegisterError::Email(_) => {
            AppError::validation(ErrorCode::InvalidEmail, "email", "invalid email")
        }
        // 密码格式为空
        RegisterError::Password(PasswordError::Empty) => map_password_error(PasswordError::Empty),
        // 密码格式错误
        RegisterError::Password(error) => map_password_error(error),
        // 仓储/DB 错误 -> 500
        RegisterError::Repository(_) => AppError::internal(err),
    }
}

pub(crate) fn map_phone_error(error: PhoneError) -> AppError {
    let message = match error {
        PhoneError::Empty => "phone is missing",
        PhoneError::Invalid => "invalid phone",
    };
    AppError::validation(ErrorCode::InvalidPhone, "phone", message)
}

pub(crate) fn map_password_error(error: PasswordError) -> AppError {
    map_password_field_error(error, "password")
}

pub(crate) fn map_password_field_error(error: PasswordError, field: &'static str) -> AppError {
    let (code, message) = match error {
        PasswordError::Empty => (ErrorCode::PasswordMissing, "password is missing"),
        PasswordError::TooShort => (ErrorCode::PasswordTooShort, "password is too short"),
        PasswordError::TooLong => (ErrorCode::PasswordTooLong, "password is too long"),
        PasswordError::TooWeak => (ErrorCode::PasswordTooWeak, "password is too weak"),
        PasswordError::Compromised => (
            ErrorCode::PasswordCompromised,
            "password has appeared in a compromised-password list",
        ),
        PasswordError::HashFailed => (
            ErrorCode::PasswordHashUnavailable,
            "password hash unavailable",
        ),
    };
    if matches!(error, PasswordError::HashFailed) {
        AppError::unavailable(code, message)
    } else {
        AppError::validation(code, field, message)
    }
}

fn invalid_refresh_token() -> AppError {
    AppError::unauthorized(ErrorCode::InvalidRefreshToken, "invalid refresh token")
}

fn invalid_access_token() -> AppError {
    AppError::unauthorized(ErrorCode::InvalidToken, "invalid token")
}
