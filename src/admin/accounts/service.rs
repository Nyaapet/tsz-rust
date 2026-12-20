use uuid::Uuid;

use crate::{
    admin::{
        AdminRole, AdminStatus, NewAdmin,
        accounts::{
            AdminAccountAdminResponse, AdminAccountsRepository, AdminAccountsRepositoryError,
            model::{
                AdminAccountAdminListFilter, AdminAccountRecord, AdminAccountUserResponse,
                AdminCreatorResponse, AdminListQuery, AdminListResponse, AdminUserListResponse,
                UserListQuery, UserListResponse,
            },
        },
        permissions::{self, AdminAuthorization},
    },
    api::{PaginatedResponse, page_meta},
    platform::{Password, PasswordError, validate_password},
    user::{
        model::{LearningSettings, UserListFilter, UserListRecord, UserStatus},
        repository::{UserError, UserRepository},
    },
};

#[derive(Debug, thiserror::Error)]
pub enum AdminAccountsServiceError {
    #[error("admin authorization failed")]
    Authorization(#[from] crate::error::AppError),
    #[error("user repository is none")]
    UserRepositoryNone,

    #[error("{0}")]
    InvalidQuery(String),

    #[error("admin not found")]
    NotFound,

    #[error("user not found")]
    UserNotFound,

    /// 治理顶点互不可管（设计 §9）：super_admin 不可被启禁用、不可被重置密码，
    /// 含超管对自己。
    #[error("super admin cannot be governed")]
    SuperAdminProtected,

    #[error("admin phone already exists")]
    AlreadyExists,

    #[error("temporary password generation failed")]
    TemporaryPasswordGeneration(#[from] getrandom::Error),

    #[error("temporary password hashing failed")]
    PasswordHash(#[source] PasswordError),

    #[error("admin accounts repository failure")]
    Repository(#[source] AdminAccountsRepositoryError),

    #[error("user repository failure")]
    UserRepository(#[source] UserError),
}

fn normalize_search_pattern(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim();

        if value.is_empty() {
            None
        } else {
            Some(format!("%{}%", escape_like_literal(value)))
        }
    })
}

fn escape_like_literal(value: &str) -> String {
    value
        .replace('\\', r"\\")
        .replace('%', r"\%")
        .replace('_', r"\_")
}

pub struct AdminAccountsService {
    repository: AdminAccountsRepository,
    user_repository: Option<UserRepository>,
}

// 排除 0/O、1/I/l 等容易看错的字符
const TEMP_PASSWORD_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
const TEMP_PASSWORD_LEN: usize = 20;
fn generate_temporary_password(subject: &str) -> Result<String, getrandom::Error> {
    loop {
        let candidate = generate_temporary_password_candidate()?;
        if validate_password(&candidate, subject).is_ok() {
            return Ok(candidate);
        }
    }
}

fn generate_temporary_password_candidate() -> Result<String, getrandom::Error> {
    let alphabet_len = TEMP_PASSWORD_ALPHABET.len();

    // 只接受能被字符集长度整除的随机数范围，避免取模偏差
    let accepted_range = 256 - (256 % alphabet_len);

    let mut password = Vec::with_capacity(TEMP_PASSWORD_LEN);
    let mut random_bytes = [0u8; 32];

    while password.len() < TEMP_PASSWORD_LEN {
        getrandom::fill(&mut random_bytes)?;

        for byte in random_bytes {
            let value = usize::from(byte);

            if value >= accepted_range {
                continue;
            }

            password.push(TEMP_PASSWORD_ALPHABET[value % alphabet_len]);

            if password.len() == TEMP_PASSWORD_LEN {
                break;
            }
        }
    }

    Ok(String::from_utf8(password).expect("字符集必须全部是 ASCII"))
}

impl AdminAccountsService {
    pub fn new(
        repository: AdminAccountsRepository,
        user_repository: Option<UserRepository>,
    ) -> Self {
        Self {
            repository,
            user_repository,
        }
    }

    pub async fn update_display_name(
        &self,
        target_id: &Uuid,
        display_name: &str,
    ) -> Result<AdminAccountAdminResponse, AdminAccountsServiceError> {
        self.governable_target(target_id).await?;
        let record = self
            .repository
            .update_display_name(target_id, display_name)
            .await
            .map_err(map_repository_error)?;
        Ok(admin_response_from(record))
    }

    pub async fn provision(
        &self,
        id: Uuid,
        actor_display_name: &str,
        phone: &str,
        display_name: &str,
    ) -> Result<(AdminAccountAdminResponse, String), AdminAccountsServiceError> {
        // 1. 生成临时密码
        let temporary_password = generate_temporary_password(phone)?;
        // 2. 计算密码hash
        let password_hash = Password::parse(&temporary_password)
            .map_err(AdminAccountsServiceError::PasswordHash)?
            .hash()
            .await
            .map_err(AdminAccountsServiceError::PasswordHash)?;

        let admin = self
            .repository
            .create(NewAdmin {
                id: Uuid::now_v7(),
                phone: phone.into(),
                display_name: display_name.to_string(),
                password_hash,
                role: AdminRole::Admin,
                must_change_password: true,
                created_by_admin_id: Some(id),
            })
            .await
            .map_err(map_repository_error)?;

        Ok((
            AdminAccountAdminResponse {
                can_publish_lexicon: false,
                id: admin.id,
                phone: admin.phone,
                display_name: admin.display_name,
                role: admin.role,
                status: admin.status,
                created_at: admin.created_at,
                updated_at: admin.updated_at,
                created_by: Some(AdminCreatorResponse {
                    id,
                    display_name: actor_display_name.into(),
                }),
            },
            temporary_password,
        ))
    }

    pub async fn admin_list(
        &self,
        query: AdminListQuery,
    ) -> Result<AdminListResponse, AdminAccountsServiceError> {
        let page = query.pagination.page.unwrap_or(1);
        let page_size = query.pagination.page_size.unwrap_or(20);

        if page == 0 {
            return Err(AdminAccountsServiceError::InvalidQuery(
                "page must be at least 1".into(),
            ));
        }

        if !(1..=100).contains(&page_size) {
            return Err(AdminAccountsServiceError::InvalidQuery(
                "page_size must be between 1 and 100".into(),
            ));
        }

        let phone_pattern = normalize_search_pattern(query.filters.phone);
        let display_name_pattern = normalize_search_pattern(query.filters.display_name);

        let limit = i64::from(page_size);
        let offset = i64::from(page - 1) * limit;

        let filter = AdminAccountAdminListFilter {
            role: query.filters.role,
            phone_pattern,
            display_name_pattern,
            limit,
            offset,
        };

        let (records, total) = self
            .repository
            .admin_list(&filter)
            .await
            .map_err(map_repository_error)?;

        let items = records.into_iter().map(admin_response_from).collect();

        Ok(PaginatedResponse {
            items,
            pagination: page_meta(page, page_size, total),
        })
    }

    /// 启禁用普通管理员（设计 §9 治理矩阵）。目标是 super_admin 一律拒绝——
    /// 治理顶点互不可管，含超管改自己。
    pub async fn set_status(
        &self,
        target_id: &Uuid,
        status: AdminStatus,
    ) -> Result<AdminAccountAdminResponse, AdminAccountsServiceError> {
        self.governable_target(target_id).await?;

        let record = self
            .repository
            .set_status(target_id, status)
            .await
            .map_err(map_repository_error)?;

        Ok(admin_response_from(record))
    }

    /// 超管重置普通管理员密码，返回仅此一次的明文临时密码。
    ///
    /// 副作用链的顺序有讲究（hardening-D5）：**先踢会话再写密码**。两步不共事务——
    /// 踢成功而写失败 = 目标被登出但旧密码仍可登录，下次重试即自愈；反序则可能落进
    /// 「会话没踢、临时密码没人知道」的死锁窗口。可失败且无副作用的步骤（生成、哈希）
    /// 全部前置，真正动数据的两步压轴。
    pub async fn reset_password(
        &self,
        target_id: &Uuid,
    ) -> Result<String, AdminAccountsServiceError> {
        let target = self.governable_target(target_id).await?;

        let temporary_password = generate_temporary_password(&target.phone)?;
        let password_hash = Password::parse(&temporary_password)
            .map_err(AdminAccountsServiceError::PasswordHash)?
            .hash()
            .await
            .map_err(AdminAccountsServiceError::PasswordHash)?;

        self.repository
            .reset_password(target_id, &password_hash)
            .await
            .map_err(map_repository_error)?;
        tracing::info!(admin_id = %target_id, "admin password reset by super admin; all sessions revoked");

        Ok(temporary_password)
    }

    /// 治理端点共用的目标解析：不存在 ⇒ `NotFound`，是超管 ⇒ `SuperAdminProtected`。
    /// role 不可变（无提级/降级端点），故此处读到的角色在后续写入前不会漂移。
    async fn governable_target(
        &self,
        target_id: &Uuid,
    ) -> Result<AdminAccountRecord, AdminAccountsServiceError> {
        let target = self
            .repository
            .find_by_id(target_id)
            .await
            .map_err(map_repository_error)?
            .ok_or(AdminAccountsServiceError::NotFound)?;

        if target.role == AdminRole::SuperAdmin {
            return Err(AdminAccountsServiceError::SuperAdminProtected);
        }

        Ok(target)
    }

    pub async fn user_list(
        &self,
        query: UserListQuery,
        authorization: &AdminAuthorization,
        online: std::collections::HashSet<Uuid>,
    ) -> Result<UserListResponse, AdminAccountsServiceError> {
        authorization.require("users.access")?;
        if query.filters.role.is_some() {
            authorization.require("users.read_basic")?;
        }
        let user_repo = self.user_repo()?;

        let page = query.pagination.page.unwrap_or(1);
        let page_size = query.pagination.page_size.unwrap_or(20);

        if page == 0 {
            return Err(AdminAccountsServiceError::InvalidQuery(
                "page must be at least 1".into(),
            ));
        }

        if !(1..=100).contains(&page_size) {
            return Err(AdminAccountsServiceError::InvalidQuery(
                "page_size must be between 1 and 100".into(),
            ));
        }

        let limit = i64::from(page_size);
        let offset = i64::from(page - 1) * limit;

        if matches!(
            (query.filters.registered_from, query.filters.registered_to),
            (Some(from), Some(to)) if from >= to
        ) {
            return Err(AdminAccountsServiceError::InvalidQuery(
                "registered_from must be earlier than registered_to".into(),
            ));
        }

        let query_pattern = normalize_search_pattern(query.filters.q);

        let filter = UserListFilter {
            is_online: query.filters.is_online,
            online_ids: query
                .filters
                .is_online
                .map(|_| online.iter().copied().collect()),
            role: query.filters.role,
            query_pattern,
            registered_from: query.filters.registered_from,
            registered_to: query.filters.registered_to,
            limit,
            offset,
        };

        let read_sensitive = authorization.has("users.read_sensitive");
        let (records, total) = if read_sensitive {
            user_repo.user_list(&filter).await.map_err(map_user_error)?
        } else {
            self.repository
                .user_list_without_sensitive(&filter)
                .await
                .map_err(map_repository_error)?
        };

        let items = records
            .into_iter()
            .map(|record| AdminAccountUserResponse {
                is_online: Some(online.contains(&record.id)),
                ..user_response_from(record, authorization)
            })
            .collect();
        Ok(AdminUserListResponse {
            online_count: online.len(),
            items,
            page: page_meta(page, page_size, total),
        })
    }

    /// 单个 C 端用户的 admin 视图（三期 `GET /users/{id}`）。
    pub async fn user_detail(
        &self,
        user_id: &Uuid,
        authorization: &AdminAuthorization,
    ) -> Result<AdminAccountUserResponse, AdminAccountsServiceError> {
        authorization.require("users.access")?;
        let record = self
            .user_repo()?
            .admin_view_by_id(user_id)
            .await
            .map_err(map_user_error)?
            .ok_or(AdminAccountsServiceError::UserNotFound)?;

        Ok(user_response_from(record, authorization))
    }

    /// 启禁用 C 端用户，事务内复核操作者权限。
    pub async fn set_user_status(
        &self,
        actor_id: Uuid,
        user_id: &Uuid,
        status: UserStatus,
    ) -> Result<AdminAccountUserResponse, AdminAccountsServiceError> {
        self.update_user(actor_id, "users.set_status", user_id, Some(status), None)
            .await
    }

    /// 改 C 端用户昵称，事务内复核 users.edit。
    /// 入参必须是已过 `DisplayName::parse` 的值——校验属于 handler 的活。
    pub async fn set_user_display_name(
        &self,
        actor_id: Uuid,
        user_id: &Uuid,
        display_name: &str,
    ) -> Result<AdminAccountUserResponse, AdminAccountsServiceError> {
        self.update_user(actor_id, "users.edit", user_id, None, Some(display_name))
            .await
    }

    async fn update_user(
        &self,
        actor_id: Uuid,
        permission: &str,
        user_id: &Uuid,
        status: Option<UserStatus>,
        display_name: Option<&str>,
    ) -> Result<AdminAccountUserResponse, AdminAccountsServiceError> {
        self.user_repo()?;
        let mut tx =
            self.repository.pool().begin().await.map_err(|error| {
                map_repository_error(AdminAccountsRepositoryError::Database(error))
            })?;
        let authorization = permissions::lock(&mut tx, actor_id).await?;
        authorization.require(permission)?;
        let record = AdminAccountsRepository::update_user(&mut tx, user_id, status, display_name)
            .await
            .map_err(map_repository_error)?
            .ok_or(AdminAccountsServiceError::UserNotFound)?;
        tx.commit()
            .await
            .map_err(|error| map_repository_error(AdminAccountsRepositoryError::Database(error)))?;
        Ok(user_response_from(record, &authorization))
    }

    fn user_repo(&self) -> Result<&UserRepository, AdminAccountsServiceError> {
        self.user_repository
            .as_ref()
            .ok_or(AdminAccountsServiceError::UserRepositoryNone)
    }
}

/// 用户行 → wire 响应（`AdminUser`）。列表与单条读写共用一份映射，保证形状不漂移。
fn user_response_from(
    record: UserListRecord,
    authorization: &AdminAuthorization,
) -> AdminAccountUserResponse {
    let read_sensitive = authorization.has("users.read_sensitive");
    let read_basic = authorization.has("users.read_basic");
    AdminAccountUserResponse {
        is_online: None,
        id: record.id,
        phone: record.phone.filter(|_| read_sensitive),
        email: record.email.filter(|_| read_sensitive),
        display_name: record.display_name,
        avatar_url: read_basic.then_some(record.avatar_url),
        roles: read_basic.then_some(record.roles),
        teacher_verified: read_basic.then_some(record.teacher_verified),
        learning_settings: read_basic.then(|| {
            record
                .cefr_level
                .zip(record.english_variant)
                .map(|(cefr_level, english_variant)| LearningSettings {
                    cefr_level,
                    english_variant,
                })
        }),
        status: read_basic.then_some(record.status),
        created_at: record.created_at,
        updated_at: read_basic.then_some(record.updated_at),
    }
}

/// 治理视图行 → wire 响应。列表与单条写操作共用一份映射，保证形状不漂移。
fn admin_response_from(record: AdminAccountRecord) -> AdminAccountAdminResponse {
    let created_by = match (record.created_by_id, record.created_by_display_name) {
        (Some(id), Some(display_name)) => Some(AdminCreatorResponse { id, display_name }),
        _ => None,
    };

    AdminAccountAdminResponse {
        can_publish_lexicon: record.can_publish_lexicon,
        id: record.id,
        phone: record.phone,
        display_name: record.display_name,
        role: record.role,
        created_by,
        status: record.status,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

fn map_repository_error(error: AdminAccountsRepositoryError) -> AdminAccountsServiceError {
    match error {
        AdminAccountsRepositoryError::AlreadyExists => AdminAccountsServiceError::AlreadyExists,
        AdminAccountsRepositoryError::NotFound => AdminAccountsServiceError::NotFound,
        other => AdminAccountsServiceError::Repository(other),
    }
}

fn map_user_error(error: UserError) -> AdminAccountsServiceError {
    AdminAccountsServiceError::UserRepository(error)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn temporary_passwords_match_generation_contract() {
        let generated = (0..8)
            .map(|_| generate_temporary_password("13800138000").unwrap())
            .collect::<Vec<_>>();

        for password in &generated {
            assert_eq!(password.len(), TEMP_PASSWORD_LEN);
            assert!(
                password
                    .bytes()
                    .all(|byte| TEMP_PASSWORD_ALPHABET.contains(&byte))
            );
            assert!(validate_password(password, "13800138000").is_ok());
        }

        assert!(
            generated.iter().collect::<HashSet<_>>().len() > 1,
            "连续生成的临时密码不应全部相同"
        );
    }

    #[test]
    fn repository_conflict_becomes_domain_conflict() {
        assert!(matches!(
            map_repository_error(AdminAccountsRepositoryError::AlreadyExists),
            AdminAccountsServiceError::AlreadyExists
        ));
    }
}
