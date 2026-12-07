use uuid::Uuid;

use crate::platform::{Email, EmailError, Password, PasswordError, Phone, PhoneError, dummy_hash};
use crate::user::display_name::generate_display_name;
use crate::user::model::{AccountDeletionChannel, UserStatus};
use crate::user::{
    model::{SubjectError, User, UserRole},
    repository::{NewUser, UserError, UserRepository},
};

pub fn normalize_identifier(identifier: &str) -> Result<String, UserError> {
    if identifier.contains('@') {
        Email::parse(identifier)
            .map_err(UserError::Email)
            .map(|e| e.into_string())
    } else {
        Phone::parse(identifier)
            .map_err(UserError::Phone)
            .map(|e| e.into_string())
    }
}

#[derive(Debug, PartialEq, Clone)]
pub struct RegisterInput {
    pub phone: Option<String>,
    pub email: Option<String>,
    pub password: String,
}

pub struct UserService {
    repository: UserRepository,
}

#[derive(Debug, thiserror::Error)]
pub enum RegisterError {
    #[error(transparent)]
    Register(#[from] SubjectError),
    #[error(transparent)]
    Phone(#[from] PhoneError),
    #[error(transparent)]
    Email(#[from] EmailError),
    #[error(transparent)]
    Password(#[from] PasswordError),
    // #[error(transparent)]
    // Code(#[from] CodeError),
    #[error(transparent)]
    Repository(#[from] UserError),
}

#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    #[error("invalid credentials")]
    InvalidCredentials, // 用户不存在或者密码不正确
    #[error("account is disabled")]
    AccountDisabled,
    #[error("identifier is invalid")]
    IdentifierInvalid,
    #[error(transparent)]
    Repository(#[from] UserError),
}

impl UserService {
    pub fn new(repository: UserRepository) -> Self {
        Self { repository }
    }

    /// 注册用户
    pub async fn register(&self, input: RegisterInput) -> Result<User, RegisterError> {
        let phone = input
            .phone
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(Phone::parse)
            .transpose()?
            .map(Phone::into_string);
        let email = input
            .email
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(Email::parse)
            .transpose()?
            .map(Email::into_string);
        if phone.is_none() && email.is_none() {
            return Err(RegisterError::Register(SubjectError::PhoneOrEmailMissing));
        }

        let password_hash = Password::parse_for_subjects(
            &input.password,
            &[
                phone.as_deref().unwrap_or(""),
                email.as_deref().unwrap_or(""),
            ],
        )?
        .hash()
        .await?;
        self.create(NewUser {
            id: Uuid::now_v7(),
            phone,
            email,
            password_hash,
            display_name: generate_display_name(),
            first_role: UserRole::Student,
            registration_ip: None,
        })
        .await
    }

    pub async fn register_verified_in(
        &self,
        connection: &mut sqlx::PgConnection,
        phone: Option<String>,
        email: Option<String>,
        password_hash: String,
        registration_ip: Option<String>,
    ) -> Result<User, RegisterError> {
        UserRepository::create_in(
            connection,
            NewUser {
                id: Uuid::now_v7(),
                phone,
                email,
                password_hash,
                display_name: generate_display_name(),
                first_role: UserRole::Student,
                registration_ip,
            },
        )
        .await
        .map_err(Self::map_create_error)
    }

    async fn create(&self, input: NewUser) -> Result<User, RegisterError> {
        self.repository
            .create(input)
            .await
            .map_err(Self::map_create_error)
    }

    fn map_create_error(error: UserError) -> RegisterError {
        match error {
            UserError::PhoneNumberAlreadyExists | UserError::EmailAlreadyExists => {
                RegisterError::Register(SubjectError::UserAlreadyExists)
            }
            other => RegisterError::Repository(other),
        }
    }

    pub async fn authenticate(&self, identifier: &str, password: &str) -> Result<User, LoginError> {
        let id = normalize_identifier(identifier).map_err(|_| LoginError::IdentifierInvalid)?;

        let user = match self.repository.get_by_identifier(&id).await {
            Ok(user) => Some(user),
            Err(UserError::NotFound) => None,
            Err(error) => return Err(LoginError::Repository(error)),
        };
        Self::authenticate_resolved(user, password).await
    }

    /// 登录限流按已解析的账号共享预算，并使用同一份用户快照验凭证。
    pub(crate) async fn authenticate_resolved(
        user: Option<User>,
        password: &str,
    ) -> Result<User, LoginError> {
        match user {
            Some(user) => {
                // 先验证密码（不透明验哈希，不跑注册策略——见 Password::verify_raw 注释）
                if !verify_login_password(password, &user.password_hash).await {
                    return Err(LoginError::InvalidCredentials);
                }
                // 密码对了，身份已证实 -> 再看状态（禁用只透传给证明了拥有改账号的人）
                if user.status == UserStatus::Disabled {
                    return Err(LoginError::AccountDisabled);
                }
                Ok(user)
            }
            // 未知账号也执行相同的凭据比较，避免泄露账号是否存在。
            None => {
                verify_login_password(password, dummy_hash()).await;
                Err(LoginError::InvalidCredentials)
            }
        }
    }

    pub async fn update_display_name(
        &self,
        user_id: Uuid,
        security_version: i64,
        display_name: crate::user::model::DisplayName,
    ) -> Result<Option<User>, UserError> {
        self.repository
            .update_display_name(user_id, security_version, display_name.as_str())
            .await
    }

    pub async fn account_deletion_target(
        &self,
        user_id: Uuid,
        channel: AccountDeletionChannel,
    ) -> Result<String, UserError> {
        let user = self.repository.get_by_id(&user_id).await?;
        match channel {
            AccountDeletionChannel::Phone => user.phone,
            AccountDeletionChannel::Email => user.email,
        }
        .ok_or(UserError::MissingSubject)
    }
}

pub(crate) async fn verify_login_password(password: &str, hash: &str) -> bool {
    Password::verify_raw(password.to_owned(), hash.to_owned()).await
}

#[cfg(test)]
mod login_password_tests {
    use super::verify_login_password;

    #[tokio::test]
    async fn legacy_bcrypt_passwords_are_verified_exactly_without_new_password_policy() {
        for password in ["RawCase!234", "RAWCASE!234", " RawCase!234 "] {
            let hash = bcrypt::hash(password, 4).unwrap();
            assert!(verify_login_password(password, &hash).await);
            for changed in [
                password.to_lowercase(),
                format!("{password}\n"),
                "WrongPass!234".to_owned(),
            ] {
                assert!(!verify_login_password(&changed, &hash).await);
            }
        }
        let hash = bcrypt::hash("RAWCASE!234", 4).unwrap();
        assert!(!verify_login_password("RawCase!234", &hash).await);
        let hash = bcrypt::hash(" RawCase!234 ", 4).unwrap();
        assert!(!verify_login_password("RawCase!234", &hash).await);
        for hash in ["invalid-hash", "$2b$invalid", "$argon2id$invalid"] {
            assert!(!verify_login_password("RawCase!234", hash).await);
        }
    }
}

#[cfg(test)]
mod default_display_name_tests {
    //! `generate_display_name` 的规格测试（随机生成的默认昵称）。
    //! 随机值没法断言确切内容，只能断言**性质**（property-based 思路）。

    use super::generate_display_name;
    use crate::user::model::DisplayName;
    use std::collections::HashSet;

    /// 生成的默认昵称必须**天然合法**：非空、能过 DisplayName 全部规则。
    /// 跑 100 次覆盖不同随机组合，避免某个词表项/数字恰好越界没被发现。
    #[test]
    fn generated_name_is_always_a_valid_display_name() {
        for _ in 0..100 {
            let name = generate_display_name();
            assert!(!name.is_empty(), "默认昵称不应为空");
            assert!(
                DisplayName::parse(&name).is_ok(),
                "生成的默认昵称应满足 DisplayName 规则：{name}"
            );
        }
    }

    /// 随机性：大量生成应基本互不相同（576 万组合，200 次碰撞概率极低）。
    /// 若生成器退化成常量或随机源坏了，这条会挂。
    #[test]
    fn generated_names_are_mostly_unique() {
        let set: HashSet<String> = (0..200).map(|_| generate_display_name()).collect();
        assert!(
            set.len() >= 190,
            "200 次生成应基本不重复，实际唯一数：{}",
            set.len()
        );
    }
}

#[cfg(test)]
mod display_name_tests {
    //! `DisplayName::parse` 的规格测试（纯函数，无需 DB）。
    //!
    //! 昵称校验与防注入约束：**长度按 Unicode
    //! code point（Rust `char`）数，不是字节**。
    //!
    //! 只依赖 `DisplayName::parse` 与 `DisplayName::as_str`——错误分支用 `matches!`
    //! 比对，成功分支比 `as_str()`，不强制 `DisplayName` 实现 `PartialEq`。

    use crate::user::model::{DisplayName, DisplayNameError};

    // ——————————————— 放行路径 ———————————————

    /// trim 两端空白后校验，存进去的是 trim 后的值。
    #[test]
    fn accepts_and_trims_plain_name() {
        let d = DisplayName::parse("  Alice  ").expect("普通昵称应通过");
        assert_eq!(d.as_str(), "Alice", "两端空白应被 trim 掉");
    }

    #[test]
    fn preserves_legal_punctuation_and_non_ascii_letters() {
        for name in ["O'Brien", "Tom&Jerry", "a\"b", "新昵称", "他/她", "Björk"] {
            let d =
                DisplayName::parse(name).unwrap_or_else(|e| panic!("{name:?} 应放行，却报 {e:?}"));
            assert_eq!(d.as_str(), name);
        }
    }

    // ——————————————— Empty（trim 后为空）———————————————

    /// trim 后为空（含纯空白、纯制表/换行）→ Empty；长度下限 1 由这条覆盖。
    /// binding 层的 min=1 只能拦原始长度，拦不住 trim 后为空，故这里必须拦。
    #[test]
    fn blank_after_trim_is_rejected() {
        for raw in ["", "   ", "\t\n "] {
            assert!(
                matches!(DisplayName::parse(raw), Err(DisplayNameError::Empty)),
                "空 / 纯空白应判 Empty：{raw:?}"
            );
        }
    }

    // ——————————————— 长度：按 char 数，不是 byte ———————————————

    #[test]
    fn accepts_fifty_unicode_characters_after_trimming() {
        let ascii = "a".repeat(50);
        let chinese = "字".repeat(50);
        let padded = format!("   {ascii}   ");
        for (raw, expected) in [(&ascii, &ascii), (&chinese, &chinese), (&padded, &ascii)] {
            let name = DisplayName::parse(raw)
                .unwrap_or_else(|e| panic!("{raw:?} trim 后恰好 50 字符，应放行，却报 {e:?}"));
            assert_eq!(name.as_str(), expected);
        }
    }

    /// 超过 50 字符 → TooLong。
    #[test]
    fn rejects_more_than_50_chars() {
        let name = "a".repeat(51);
        assert!(
            matches!(DisplayName::parse(&name), Err(DisplayNameError::TooLong)),
            "51 字符应判 TooLong"
        );
    }

    // ——————————————— 禁用字符：< > ———————————————

    /// 出现 `<` 或 `>` 于任意位置 → ForbiddenCharacters（防 XSS 标签）。
    #[test]
    fn rejects_angle_brackets() {
        for bad in ["<script>", "a<b", "a>b", "<", ">"] {
            assert!(
                matches!(
                    DisplayName::parse(bad),
                    Err(DisplayNameError::ForbiddenCharacters)
                ),
                "含尖括号应判 ForbiddenCharacters：{bad:?}"
            );
        }
    }

    // ——————————————— 禁用字符：控制符 ———————————————

    /// 控制符（NUL / 换行 / 制表 / 回车，`char::is_control`）→ ForbiddenCharacters。
    /// NUL 会让 Postgres 报编码错(500)，控制字符会破坏渲染，必须在此拦下。
    #[test]
    fn rejects_control_chars() {
        for bad in ["a\u{0}b", "a\nb", "a\tb", "a\rb"] {
            assert!(
                matches!(
                    DisplayName::parse(bad),
                    Err(DisplayNameError::ForbiddenCharacters)
                ),
                "含控制符应判 ForbiddenCharacters：{bad:?}"
            );
        }
    }

    // ——————————————— 禁用字符：Unicode Cf（格式类）———————————————

    /// Unicode General_Category = Cf 的字符（零宽空格、BOM、bidi 标记/override）
    /// → ForbiddenCharacters。这类字符能通过 trim，却造成视觉空白/错乱或 bidi 攻击。
    ///
    /// ⚠️ 实现要点：std **没有**直接的 Cf 判定（`char::is_control` 不含 Cf，
    /// 这批字符都不是 control，`is_ascii_control` 更不含它们）。需按 Unicode
    /// General_Category 判断——可引 `unicode-properties` 或
    /// `unicode-general-category` crate；别只硬编码下面这几个字符
    /// （测试只取代表样本，硬编码能过测试但会漏其它 Cf）。
    #[test]
    fn rejects_unicode_cf() {
        for bad in [
            "a\u{200b}b",  // ZERO WIDTH SPACE
            "\u{feff}foo", // BOM / ZERO WIDTH NO-BREAK SPACE
            "a\u{202e}b",  // RIGHT-TO-LEFT OVERRIDE（bidi 攻击）
            "a\u{200f}b",  // RIGHT-TO-LEFT MARK
        ] {
            assert!(
                matches!(
                    DisplayName::parse(bad),
                    Err(DisplayNameError::ForbiddenCharacters)
                ),
                "含 Unicode Cf 应判 ForbiddenCharacters：{bad:?}"
            );
        }
    }
}
