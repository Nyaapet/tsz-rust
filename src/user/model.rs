use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use unicode_general_category::{GeneralCategory, get_general_category};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::user::repository::UserError;

#[derive(sqlx::Type, Debug, Serialize, Deserialize, PartialEq, Clone, Copy, ToSchema)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum UserStatus {
    Active,
    Disabled,
}

#[derive(sqlx::Type, Debug, PartialEq, Clone, Copy, Serialize, utoipa::ToSchema, Deserialize)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum UserRole {
    Student,
    Teacher,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountDeletionChannel {
    Phone,
    Email,
}

impl UserStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            UserStatus::Active => "active",
            UserStatus::Disabled => "disabled",
        }
    }
}

impl UserRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            UserRole::Student => "student",
            UserRole::Teacher => "teacher",
        }
    }
}

#[derive(sqlx::Type, Debug, Serialize, Deserialize, PartialEq, Clone, Copy, ToSchema)]
#[sqlx(type_name = "text")]
pub enum CefrLevel {
    #[serde(rename = "Pre-A1")]
    #[sqlx(rename = "Pre-A1")]
    PreA1,
    A1,
    A2,
    B1,
    B2,
    C1,
    C2,
}

#[derive(sqlx::Type, Debug, Serialize, Deserialize, PartialEq, Clone, Copy, ToSchema)]
#[sqlx(type_name = "text")]
pub enum EnglishVariant {
    BrE,
    AmE,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, sqlx::FromRow, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningSettings {
    #[serde(deserialize_with = "deserialize_string_enum")]
    pub cefr_level: CefrLevel,
    #[serde(deserialize_with = "deserialize_string_enum")]
    pub english_variant: EnglishVariant,
}

// Unit enums otherwise accept externally tagged JSON objects as well as strings.
pub(crate) fn deserialize_string_enum<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    let value = String::deserialize(deserializer)?;
    T::deserialize(serde::de::IntoDeserializer::into_deserializer(value))
}

#[derive(Debug, thiserror::Error)]
pub enum CodeError {
    #[error("code is empty")]
    Empty,
    #[error("code is invalid")]
    Invalid,
}

#[derive(Debug, thiserror::Error)]
pub enum SubjectError {
    #[error("user already exists")]
    UserAlreadyExists,
    #[error("phone or email is missing")]
    PhoneOrEmailMissing,
    #[error("duplicate subject")]
    DuplicateSubject,
    #[error(transparent)]
    Repository(#[from] UserError),
}

#[derive(Debug, PartialEq, Clone, sqlx::FromRow)]
pub struct User {
    pub id: Uuid,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub status: UserStatus,
    pub last_active_role: Option<UserRole>,
    pub password_hash: String,
    pub security_version: i64,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub avatar_url: String,
}

impl User {
    /// 当前活跃角色，未设置时兜底 Student。
    /// JWT role claim 与各响应 `active_role`/`role` 的**唯一**策略点——
    /// 兜底规则要变只改这里，token 里的角色才不会与接口返回的角色漂移。
    pub fn active_role(&self) -> UserRole {
        self.last_active_role.unwrap_or(UserRole::Student)
    }
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum DisplayNameError {
    #[error("display name cannot be empty")]
    Empty,
    #[error("display name cannot be longer than 50 characters")]
    TooLong,
    #[error("display name contains forbidden characters")]
    ForbiddenCharacters,
}

pub struct DisplayName(String);

impl DisplayName {
    pub fn parse(raw: &str) -> Result<Self, DisplayNameError> {
        // 1) trim
        let display_name = raw.trim();
        // 2) empty
        if display_name.is_empty() {
            return Err(DisplayNameError::Empty);
        }
        // 3) 长度按chars().count()数，大于50 -> TooLong (中文昵称是3不是9)
        let size = display_name.chars().count();

        if size > 50 {
            return Err(DisplayNameError::TooLong);
        }

        // 4) 禁用尖括号、控制字符和 Unicode Cf（如零宽空格、BOM、bidi 标记）。
        if display_name.chars().any(|c| {
            matches!(c, '<' | '>')
                || c.is_control()
                || get_general_category(c) == GeneralCategory::Format
        }) {
            return Err(DisplayNameError::ForbiddenCharacters);
        }

        Ok(DisplayName(display_name.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

#[derive(Debug)]
pub(crate) struct UserListFilter {
    pub is_online: Option<bool>,
    pub online_ids: Option<Vec<Uuid>>,
    pub role: Option<UserRole>,
    pub query_pattern: Option<String>,
    pub registered_from: Option<DateTime<Utc>>,
    pub registered_to: Option<DateTime<Utc>>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct UserListRecord {
    pub id: Uuid,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub display_name: String,
    pub avatar_url: String,
    pub roles: Vec<UserRole>,
    pub teacher_verified: bool,
    pub cefr_level: Option<CefrLevel>,
    pub english_variant: Option<EnglishVariant>,
    pub status: UserStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
