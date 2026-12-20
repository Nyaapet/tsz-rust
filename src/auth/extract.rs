use axum::extract::FromRequestParts;
use uuid::Uuid;

use crate::constant::TOKEN_SCHEMA;
use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};

#[derive(Debug)]
pub struct AuthUser {
    pub subject: Uuid,
    pub role: String,
    pub security_version: i64,
}

impl AuthUser {
    /// Start a consistent multi-query account read. PostgreSQL raises 40001
    /// when a concurrent profile edit commits while FOR SHARE is waiting.
    /// Retry only this initial lock, before any caller work or side effects.
    pub(crate) async fn read_snapshot(
        &self,
        pool: &sqlx::PgPool,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, AppError> {
        let mut retries = 2;
        loop {
            let mut tx = pool
                .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
                .await
                .map_err(AppError::internal)?;
            let account = sqlx::query(
                "SELECT id FROM users WHERE id=$1 AND status='active' AND security_version=$2 FOR SHARE",
            )
            .bind(self.subject)
            .bind(self.security_version)
            .fetch_optional(&mut *tx)
            .await;
            match account {
                Ok(Some(_)) => {
                    crate::account_deletion::ensure_not_effective_in(&mut tx, self.subject).await?;
                    return Ok(tx);
                }
                Ok(None) => return Err(invalid_token()),
                Err(sqlx::Error::Database(e))
                    if retries > 0 && e.code().as_deref() == Some("40001") =>
                {
                    tx.rollback().await.map_err(AppError::internal)?;
                    retries -= 1;
                }
                Err(e) => return Err(AppError::internal(e)),
            }
        }
    }
}

/// 仅用于读取本人资料、绑定和账号安全流程；业务 handler 应使用 AuthUser。
#[derive(Debug)]
pub struct SessionUser(pub AuthUser);

impl FromRequestParts<AppState> for SessionUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        authenticate(parts, state, false).await.map(Self)
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        authenticate(parts, state, true).await
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AccessExpiry(pub i64);

async fn authenticate(
    parts: &mut axum::http::request::Parts,
    state: &AppState,
    require_phone: bool,
) -> Result<AuthUser, AppError> {
    // 1) 取Authorization 头 -> 缺 -> Error(Unauthenticated)
    let header_value = parts
        .headers
        .get("Authorization")
        .ok_or_else(invalid_token)?;
    // 2) 拆“Bearer ” -> 缺 -> Error(Unauthenticated)
    let (scheme, token) = header_value
        .to_str()
        .map_err(|_| invalid_token())?
        .split_once(' ')
        .ok_or_else(invalid_token)?;

    if !scheme.eq_ignore_ascii_case(TOKEN_SCHEMA) {
        return Err(invalid_token());
    }

    // 3) state.token_manager.parse(token) → Expired/Invalid 都 → Err(Unauthenticated)
    //    （决策②:两种都笼统 401,不区分）
    let user = state
        .token_manager
        .parse(token)
        .map_err(|_| invalid_token())?;
    let auth = AuthUser {
        subject: user.subject,
        role: user.role,
        security_version: user.security_version,
    };
    check_account(&state.pool, &auth, require_phone).await?;
    parts.extensions.insert(AccessExpiry(user.expires_at));
    Ok(auth)
}

pub(crate) async fn check_account(
    pool: &sqlx::PgPool,
    user: &AuthUser,
    require_phone: bool,
) -> Result<(), AppError> {
    let account = sqlx::query_as::<_, (i64, Option<String>)>(
        "SELECT security_version, phone FROM users WHERE id = $1 AND status = 'active' AND NOT EXISTS (SELECT 1 FROM account_deletion_requests d WHERE d.user_id=users.id AND d.status='pending' AND d.effective_at<=clock_timestamp())",
    )
    .bind(user.subject)
    .fetch_optional(pool)
    .await
    .map_err(AppError::internal)?;
    if account.as_ref().map(|row| row.0) != Some(user.security_version) {
        return Err(invalid_token());
    }
    if require_phone && account.is_some_and(|(_, phone)| phone.is_none()) {
        return Err(AppError::forbidden(
            ErrorCode::PhoneBindingRequired,
            "phone binding required",
        ));
    }
    Ok(())
}

fn invalid_token() -> AppError {
    AppError::unauthorized(ErrorCode::InvalidToken, "invalid token")
}
