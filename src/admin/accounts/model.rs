use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    admin::{AdminRole, AdminStatus},
    api::{ListQuery, PaginatedResponse},
    user::model::{LearningSettings, UserRole, UserStatus},
};

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminCreatorResponse {
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminAccountAdminResponse {
    pub can_publish_lexicon: bool,
    pub id: Uuid,
    pub phone: String,
    pub display_name: String,
    pub role: AdminRole,
    pub created_by: Option<AdminCreatorResponse>,
    pub status: AdminStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminAccountUserResponse {
    /// 仅列表返回。通知 SSE 已连接或最后一次断开未满 30 秒。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub is_online: Option<bool>,
    pub id: Uuid,
    /// 完整手机号仅对 users.read_sensitive 可见；无权限或未绑定时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub phone: Option<String>,
    /// 完整邮箱仅对 users.read_sensitive 可见；无权限或未绑定时省略。
    #[schema(nullable = false)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub display_name: String,
    /// 仅对 users.read_basic 可见。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub avatar_url: Option<String>,
    /// 仅对 users.read_basic 可见。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub roles: Option<Vec<UserRole>>,
    /// 仅对 users.read_basic 可见。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub teacher_verified: Option<bool>,
    /// 仅对 users.read_basic 可见；尚未配置学习设置时为 null，无权限时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learning_settings: Option<Option<LearningSettings>>,
    /// 仅对 users.read_basic 可见。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub status: Option<UserStatus>,
    pub created_at: DateTime<Utc>,
    /// 仅对 users.read_basic 可见。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminUserListResponse {
    /// 全站在线账号数，不受筛选与分页影响。
    pub online_count: usize,
    pub items: Vec<AdminAccountUserResponse>,
    pub page: crate::api::PaginationMeta,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AdminListQueryParams {
    /// 管理员角色筛选
    pub role: Option<AdminRole>,

    /// 手机号
    pub phone: Option<String>,

    /// 昵称
    pub display_name: Option<String>,
}

/// `/admins/{admin_id}/...` 的路径参数。
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Path)]
pub struct AdminIdPath {
    pub admin_id: Uuid,
}

/// `/users/{id}/...` 的路径参数。
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Path)]
pub struct AdminUserIdPath {
    pub id: Uuid,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UserListQueryParams {
    /// 按通知 SSE 在线状态筛选，省略时返回全部。
    pub is_online: Option<bool>,
    /// 按用户持有的角色筛选
    pub role: Option<UserRole>,
    /// 手机号、邮箱或昵称的字面子串匹配；无 users.read_sensitive 时仅匹配昵称。
    pub q: Option<String>,
    /// 注册时间下界（含，RFC 3339）
    pub registered_from: Option<DateTime<Utc>>,
    /// 注册时间上界（不含，RFC 3339）
    pub registered_to: Option<DateTime<Utc>>,
}

pub type AdminListResponse = PaginatedResponse<AdminAccountAdminResponse>;
pub type UserListResponse = AdminUserListResponse;
pub type AdminListQuery = ListQuery<AdminListQueryParams>;
pub type UserListQuery = ListQuery<UserListQueryParams>;

#[derive(Debug)]
pub(crate) struct AdminAccountAdminListFilter {
    pub role: Option<AdminRole>,
    pub phone_pattern: Option<String>,
    pub display_name_pattern: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct AdminAccountRecord {
    pub can_publish_lexicon: bool,
    pub id: Uuid,
    pub phone: String,
    pub display_name: String,
    pub role: AdminRole,
    pub status: AdminStatus,

    pub created_by_id: Option<Uuid>,
    pub created_by_display_name: Option<String>,

    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
