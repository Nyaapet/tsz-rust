use serde::Deserialize;
use std::net::{IpAddr, Ipv4Addr};
use std::num::{NonZeroU8, NonZeroU16};

use crate::platform::storage::ObjectStorageConfig;
use crate::speech::AzureSpeechConfig;

#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
pub struct SmartLexiconV3Flags {
    #[serde(
        default,
        rename = "smart_lexicon_v3_read",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub read: bool,
    #[serde(
        default,
        rename = "smart_lexicon_v3_create",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub create: bool,
    #[serde(
        default,
        rename = "smart_lexicon_v3_edit",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub edit: bool,
    #[serde(
        default,
        rename = "smart_lexicon_v3_publish",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub publish: bool,
    #[serde(
        default,
        rename = "smart_lexicon_v3_projection",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub projection: bool,
    #[serde(
        default,
        rename = "smart_lexicon_v3_sentence_associations",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub sentence_associations: bool,
    #[serde(
        default,
        rename = "smart_lexicon_v3_sentence_target_discovery",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub sentence_target_discovery: bool,
    /// Deprecated: accepted for configuration compatibility only; no longer enables any behavior.
    #[serde(
        default,
        rename = "smart_lexicon_v3_draft_relation_prebinding",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub draft_relation_prebinding: bool,
}

fn deserialize_explicit_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    value
        .parse()
        .map_err(|_| serde::de::Error::custom("expected true or false"))
}

impl SmartLexiconV3Flags {
    #[doc(hidden)]
    pub const fn all_enabled() -> Self {
        Self {
            read: true,
            create: true,
            edit: true,
            publish: true,
            projection: true,
            sentence_associations: true,
            sentence_target_discovery: true,
            draft_relation_prebinding: true,
        }
    }

    #[doc(hidden)]
    pub const fn all_disabled() -> Self {
        Self {
            read: false,
            create: false,
            edit: false,
            publish: false,
            projection: false,
            sentence_associations: false,
            sentence_target_discovery: false,
            draft_relation_prebinding: false,
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    #[serde(skip)]
    pub interface_languages: crate::i18n::InterfaceLanguages,
    #[serde(default = "default_port")]
    pub port: NonZeroU16,
    /// Per-process application pool. Maintenance connections are separate.
    #[serde(default)]
    pub database_max_connections: Option<NonZeroU16>,
    #[serde(default = "default_bind_ip")]
    pub bind_ip: IpAddr,
    /// 部署候选在 loopback 上验收时关闭所有后台 worker，避免隔离窗口内产生业务写入。
    #[serde(default)]
    pub deployment_smoke_only: bool,
    /// Opt in exactly one existing batch on the test-resources deployment.
    #[serde(default)]
    pub dictation_auto_review_batch: Option<uuid::Uuid>,
    #[serde(skip)]
    pub dictation_bulk_approval: Option<crate::dictation_batches::model::DictationBulkScope>,
    /// 邀请奖励默认关闭；金额缺省时不发放。
    #[serde(default)]
    pub invitation_reward_enabled: bool,
    /// 独立登录奖励停发开关；仍须每日奖励政策到达生效日。修改后须重启全部实例。
    #[serde(default)]
    pub login_reward_enabled: bool,
    #[serde(default)]
    pub learning_memory_enabled: bool,
    #[serde(default)]
    pub learning_skills_enabled: bool,
    #[serde(default)]
    pub multiselect_review_enabled: bool,
    #[serde(default)]
    pub private_recommendations_enabled: bool,
    /// Recommendation UI and writes are limited to this exact test-resource run.
    #[serde(default)]
    pub private_recommendations_run_id: Option<String>,
    #[serde(default)]
    pub class_name_suggestions_shared: bool,
    /// Enable the shared example requirements for publishing new lexicon revisions.
    #[serde(default)]
    pub lexicon_next_sentence_publication_required: bool,
    /// Require model review and explicit confirmation of every disputed example.
    #[serde(default)]
    pub lexicon_next_example_review_required: bool,
    #[serde(default)]
    pub lexicon_next_entry_assistant_enabled: bool,
    #[serde(default)]
    pub invitation_reward_amount: Option<i64>,
    pub database_url: String,
    pub jwt_secret: String,
    #[serde(default = "default_refresh_ttl_days")]
    pub refresh_ttl_days: u64,
    #[serde(default = "default_access_ttl_minutes")]
    pub access_ttl_minutes: u64,
    #[serde(default = "default_otp_ttl_minutes")]
    pub otp_ttl_minutes: u64,
    #[serde(default = "default_otp_cooldown_seconds")]
    pub otp_cooldown_seconds: u64,
    #[serde(default = "default_otp_daily_limit")]
    pub otp_daily_limit: u64,
    // NonZeroU8：类型即约束——envy 解析期即拒 0（"错一次即毁"）/负数/越界，
    // 传给 store 的 max_attempts:u8 无需 `as` 截断（对齐 port: NonZeroU16 的做法）。
    #[serde(default = "default_otp_max_attempts")]
    pub otp_max_attempts: NonZeroU8,
    pub redis_url: String,
    #[serde(default = "default_cookie_secure")]
    pub cookie_secure: bool,
    pub admin_jwt_secret: String,
    #[serde(default = "default_admin_access_ttl_minutes")]
    pub admin_access_ttl_minutes: u64,
    #[serde(default = "default_admin_refresh_ttl_days")]
    pub admin_refresh_ttl_days: u64,
    #[serde(flatten)]
    pub smart_lexicon_v3_flags: SmartLexiconV3Flags,
    #[serde(skip)]
    pub object_storage: ObjectStorageConfig,
    #[serde(skip)]
    pub test_resources: Option<crate::test_resources::TestResourcesConfig>,
    /// 仅测试环境允许通过精确登记的批次清理发布历史和关联音频。
    #[serde(default)]
    pub test_resource_purge_enabled: bool,
    #[serde(default)]
    pub avatar_public_base_url: Option<String>,
    #[serde(skip)]
    pub azure_speech: Option<AzureSpeechConfig>,
}

fn default_refresh_ttl_days() -> u64 {
    30
}

fn default_access_ttl_minutes() -> u64 {
    15
}

fn default_otp_ttl_minutes() -> u64 {
    10
}
fn default_otp_cooldown_seconds() -> u64 {
    60
}
fn default_otp_daily_limit() -> u64 {
    10
}
fn default_otp_max_attempts() -> NonZeroU8 {
    NonZeroU8::new(5).unwrap()
}
fn default_port() -> NonZeroU16 {
    NonZeroU16::new(8383).unwrap()
}

fn default_bind_ip() -> IpAddr {
    Ipv4Addr::UNSPECIFIED.into()
}

fn default_cookie_secure() -> bool {
    true // 生产环境配置成true
}
fn default_admin_access_ttl_minutes() -> u64 {
    15
}
fn default_admin_refresh_ttl_days() -> u64 {
    7
}

impl Config {
    pub fn active_invitation_reward_amount(&self) -> Option<i64> {
        self.invitation_reward_amount
            .filter(|_| self.invitation_reward_enabled)
    }

    fn validate_avatar_config(&self) -> Result<(), envy::Error> {
        let invalid = || {
            envy::Error::Custom("avatars requires private storage, a 5242880 byte limit, TTL <=600s and a safe AVATAR_PUBLIC_BASE_URL".into())
        };
        let Some(policy) = self.object_storage.policy("avatars") else {
            if self.avatar_public_base_url.is_some() {
                return Err(invalid());
            }
            return Ok(());
        };
        if policy.privacy() != crate::platform::storage::StoragePrivacy::Private
            || policy.max_object_size() != crate::avatar::MAX_BYTES
            || policy.presign_ttl().as_secs() > 600
        {
            return Err(invalid());
        }
        let url = self.avatar_public_base_url.as_deref().ok_or_else(invalid)?;
        let parsed = reqwest::Url::parse(url).map_err(|_| invalid())?;
        let local = parsed.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if !(parsed.scheme() == "https" || (parsed.scheme() == "http" && local))
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || parsed.cannot_be_a_base()
            || parsed.path().trim_end_matches('/').is_empty()
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// 从任意键值对解析配置——纯函数，不触碰进程环境，因此可单元测试。
    /// 生产的 [`load_config`] 与测试都走这条路径，保证被测逻辑即生产逻辑。
    pub fn from_pairs<I>(pairs: I) -> Result<Self, envy::Error>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let pairs = pairs.into_iter().collect::<Vec<_>>();
        let object_storage = ObjectStorageConfig::from_pairs(pairs.iter().cloned())
            .map_err(|error| envy::Error::Custom(error.to_string()))?;
        let azure_speech = AzureSpeechConfig::from_pairs(pairs.iter().cloned())
            .map_err(|error| envy::Error::Custom(error.to_string()))?;
        let test_resources =
            crate::test_resources::TestResourcesConfig::from_pairs(&pairs, &object_storage)
                .map_err(envy::Error::Custom)?;
        let interface_languages = crate::i18n::InterfaceLanguages::from_pairs(&pairs)?;
        let bulk_approval = pairs.iter().find(|(key, _)| key == "DICTATION_BULK_APPROVAL")
            .map(|(_, value)| {
                use crate::dictation_batches::model::DictationBulkScope;
                DictationBulkScope::from_config(value)
                    .filter(|_| test_resources.is_some() && azure_speech.is_some())
                    .ok_or_else(|| envy::Error::Custom(
                        "DICTATION_BULK_APPROVAL requires test resources, Azure speech and a valid batch scope".into(),
                    ))
            }).transpose()?;
        let mut cfg: Self = envy::from_iter(pairs)?;
        cfg.dictation_bulk_approval = bulk_approval;
        cfg.interface_languages = interface_languages;
        cfg.object_storage = object_storage;
        cfg.test_resources = test_resources;
        cfg.azure_speech = azure_speech;
        if cfg.dictation_auto_review_batch.is_some_and(|id| {
            id.is_nil() || cfg.test_resources.is_none() || cfg.azure_speech.is_none()
        }) {
            return Err(envy::Error::Custom(
                "DICTATION_AUTO_REVIEW_BATCH requires test resources, Azure speech and a non-nil batch UUID".into(),
            ));
        }
        cfg.validate_avatar_config()?;
        if cfg
            .invitation_reward_amount
            .is_some_and(|amount| amount <= 0)
        {
            return Err(envy::Error::Custom(
                "INVITATION_REWARD_AMOUNT must be a positive i64".into(),
            ));
        }
        for (name, secret) in [
            ("JWT_SECRET", &cfg.jwt_secret),
            ("ADMIN_JWT_SECRET", &cfg.admin_jwt_secret),
        ] {
            // 长度不能证明随机性；这里拦截误配置，密钥仍须用 CSPRNG 生成。
            if secret.len() < 32
                || secret.chars().any(char::is_whitespace)
                || secret.to_ascii_lowercase().starts_with("replace-with-")
                || secret.chars().all(|value| secret.starts_with(value))
            {
                tracing::error!(
                    event = "invalid_jwt_secret",
                    field = name,
                    "use a distinct random secret of at least 32 bytes; generate with openssl rand -base64 32"
                );
                return Err(envy::Error::Custom(format!(
                    "{name} must contain at least 32 bytes and must not be a placeholder, whitespace or a repeated character; generate it with openssl rand -base64 32"
                )));
            }
        }
        // 两把密钥相同 = per-realm 隔离塌一半,启动即失败(admin-design.md §13)
        if cfg.admin_jwt_secret == cfg.jwt_secret {
            return Err(envy::Error::Custom(
                "ADMIN_JWT_SECRET must differ from JWT_SECRET".into(),
            ));
        }
        Ok(cfg)
    }
}

/// 生产入口：加载 `.env`（存在则读），再从进程环境解析配置。
pub fn load_config() -> Result<Config, envy::Error> {
    dotenvy::from_filename(".env").ok();
    Config::from_pairs(std::env::vars())
}

#[cfg(test)]
mod tests {
    use super::*;

    // —— 测试脚手架（对标 testing-guide 维度四：数据集中构造）——

    // 一份「必填项齐全」的合法基线，测试只声明与它的差异（Object Mother）。
    fn valid_baseline() -> Vec<(&'static str, &'static str)> {
        vec![
            ("DATABASE_URL", "postgres://localhost/tsz"),
            ("JWT_SECRET", "b8Ym3xNq7Pz5Av9Kc2Rh6Dt4Wj1Fse0L"),
            // Redis 是硬依赖（见 docs/redis-design.md §4），与 DATABASE_URL 同级必填，
            // 故基线里备齐，其余测试才能只声明「与基线的差异」。
            ("REDIS_URL", "redis://localhost:6379/0"),
            // admin realm 第二把签名密钥（admin-design.md §4）：与 JWT_SECRET 同级必填——
            // 双防线 = per-realm secret + aud 校验，密钥不分离则防线塌一半。
            ("ADMIN_JWT_SECRET", "m9Vq2Bs7Hk4Xa6Rc1Zn8Pw3Dt5Jf0LeY"),
        ]
    }

    // 走生产接缝 Config::from_pairs —— 与 load_config 相同的解析路径，
    // 但喂入键值对、不触碰进程全局环境变量（testing-guide 铁律 7：禁 set_var）。
    fn parse(pairs: &[(&str, &str)]) -> Result<Config, envy::Error> {
        Config::from_pairs(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())))
    }

    fn smart_lexicon_v3_flag_values(flags: SmartLexiconV3Flags) -> [bool; 5] {
        [
            flags.read,
            flags.create,
            flags.edit,
            flags.publish,
            flags.projection,
        ]
    }

    #[test]
    fn avatar_configuration_is_all_or_nothing_and_rejects_unsafe_urls() {
        let mut input = valid_baseline();
        input.extend([
            ("OBJECT_STORAGE_SPACES", "avatars"),
            ("OBJECT_STORAGE_AVATARS_BACKEND", "oss"),
            (
                "OBJECT_STORAGE_AVATARS_OSS_ENDPOINT",
                "https://oss-cn-hangzhou.aliyuncs.com",
            ),
            ("OBJECT_STORAGE_AVATARS_OSS_REGION", "cn-hangzhou"),
            ("OBJECT_STORAGE_AVATARS_OSS_BUCKET", "avatar-test-bucket"),
            ("OBJECT_STORAGE_AVATARS_OSS_ROOT", "/avatars"),
            ("OBJECT_STORAGE_AVATARS_OSS_ACCESS_KEY_ID", "test-only-id"),
            (
                "OBJECT_STORAGE_AVATARS_OSS_ACCESS_KEY_SECRET",
                "test-only-secret",
            ),
            ("OBJECT_STORAGE_AVATARS_PRIVACY", "private"),
            ("OBJECT_STORAGE_AVATARS_MAX_OBJECT_SIZE_BYTES", "5242880"),
            ("OBJECT_STORAGE_AVATARS_PRESIGN_TTL_SECONDS", "600"),
            ("OBJECT_STORAGE_AVATARS_CACHE_CONTROL", "none"),
        ]);
        assert!(parse(&input).is_err());
        for url in [
            "https://api.example/api/v1/avatars",
            "http://localhost:8396/api/v1/avatars",
        ] {
            let mut pairs = input.clone();
            pairs.push(("AVATAR_PUBLIC_BASE_URL", url));
            assert!(parse(&pairs).is_ok());
        }
        for url in [
            "http://api.example/avatars",
            "https://user:password@api.example/avatars",
            "https://api.example/avatars?q=secret",
            "https://api.example/avatars#fragment",
            "file:///avatars",
        ] {
            let mut pairs = input.clone();
            pairs.push(("AVATAR_PUBLIC_BASE_URL", url));
            assert!(parse(&pairs).is_err());
        }
        input.push((
            "AVATAR_PUBLIC_BASE_URL",
            "https://api.example/api/v1/avatars",
        ));
        for (field, value) in [
            ("OBJECT_STORAGE_AVATARS_PRIVACY", "public"),
            ("OBJECT_STORAGE_AVATARS_PRESIGN_TTL_SECONDS", "601"),
            ("OBJECT_STORAGE_AVATARS_MAX_OBJECT_SIZE_BYTES", "10485760"),
        ] {
            let mut pairs = input.clone();
            pairs.iter_mut().find(|(key, _)| *key == field).unwrap().1 = value;
            assert!(parse(&pairs).is_err());
        }
        let mut disabled = valid_baseline();
        disabled.push(("AVATAR_PUBLIC_BASE_URL", "https://api.example/avatars"));
        assert!(parse(&disabled).is_err());
    }

    #[test]
    fn login_reward_switch_defaults_off_and_requires_a_boolean() {
        assert!(!parse(&valid_baseline()).unwrap().login_reward_enabled);
        let mut input = valid_baseline();
        input.push(("LOGIN_REWARD_ENABLED", "true"));
        assert!(parse(&input).unwrap().login_reward_enabled);
        input.pop();
        input.push(("LOGIN_REWARD_ENABLED", "yes"));
        assert!(parse(&input).is_err());
    }

    #[test]
    fn learning_memory_switch_defaults_off_and_requires_a_boolean() {
        assert!(!parse(&valid_baseline()).unwrap().learning_memory_enabled);
        let mut input = valid_baseline();
        input.push(("LEARNING_MEMORY_ENABLED", "true"));
        assert!(parse(&input).unwrap().learning_memory_enabled);
        input.pop();
        input.push(("LEARNING_MEMORY_ENABLED", "yes"));
        assert!(parse(&input).is_err());
    }

    #[test]
    fn next_sentence_publication_requirements_are_opt_in() {
        let mut input = valid_baseline();
        assert!(
            !parse(&input)
                .unwrap()
                .lexicon_next_sentence_publication_required
        );
        input.push(("LEXICON_NEXT_SENTENCE_PUBLICATION_REQUIRED", "true"));
        assert!(
            parse(&input)
                .unwrap()
                .lexicon_next_sentence_publication_required
        );
    }

    #[test]
    fn dictation_auto_review_is_disabled_without_test_resources() {
        let mut input = valid_baseline();
        assert_eq!(parse(&input).unwrap().dictation_auto_review_batch, None);
        input.push((
            "DICTATION_AUTO_REVIEW_BATCH",
            "01a28e39-10ae-709b-b73f-a499e3403ac6",
        ));
        assert!(parse(&input).is_err());
    }

    #[test]
    fn test_resource_purge_is_opt_in_and_requires_true_or_false() {
        assert!(
            !parse(&valid_baseline())
                .unwrap()
                .test_resource_purge_enabled
        );
        let mut input = valid_baseline();
        input.push(("TEST_RESOURCE_PURGE_ENABLED", "true"));
        assert!(parse(&input).unwrap().test_resource_purge_enabled);
        input.pop();
        input.push(("TEST_RESOURCE_PURGE_ENABLED", "yes"));
        assert!(parse(&input).is_err());
    }

    #[test]
    fn invitation_reward_requires_explicit_positive_amount_and_enablement() {
        let cfg = parse(&valid_baseline()).unwrap();
        assert!(!cfg.invitation_reward_enabled);
        assert_eq!(cfg.invitation_reward_amount, None);
        assert_eq!(cfg.active_invitation_reward_amount(), None);
        for invalid in ["0", "-1", "9223372036854775808", "1.5"] {
            let mut input = valid_baseline();
            input.push(("INVITATION_REWARD_AMOUNT", invalid));
            assert!(parse(&input).is_err());
        }
        let mut input = valid_baseline();
        input.push(("INVITATION_REWARD_ENABLED", "true"));
        let cfg = parse(&input).unwrap();
        assert!(cfg.invitation_reward_enabled);
        assert_eq!(cfg.invitation_reward_amount, None);
        assert_eq!(cfg.active_invitation_reward_amount(), None);
        input.push(("INVITATION_REWARD_AMOUNT", "9223372036854775807"));
        assert_eq!(
            parse(&input).unwrap().active_invitation_reward_amount(),
            Some(i64::MAX)
        );
        input.retain(|(key, _)| *key != "INVITATION_REWARD_ENABLED");
        assert_eq!(
            parse(&input).unwrap().active_invitation_reward_amount(),
            None
        );
    }

    #[test]
    fn port_falls_back_to_default_when_absent() {
        // Arrange：只给必填项
        let input = valid_baseline();
        // Act
        let cfg = parse(&input).expect("必填项齐全应能解析");
        // Assert
        assert_eq!(cfg.port.get(), 8383, "省略 PORT 时应回落到默认端口 8383");
        assert_eq!(cfg.bind_ip, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert!(!cfg.deployment_smoke_only);
    }

    #[test]
    fn all_fields_parsed_when_present() {
        let mut input = valid_baseline();
        input.extend([
            ("PORT", "9000"),
            ("BIND_IP", "127.0.0.1"),
            ("DEPLOYMENT_SMOKE_ONLY", "true"),
        ]);

        let cfg = parse(&input).expect("字段齐全应能解析");

        assert_eq!(cfg.port.get(), 9000);
        assert_eq!(cfg.bind_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(cfg.deployment_smoke_only);
        assert_eq!(cfg.database_url, "postgres://localhost/tsz");
        assert_eq!(cfg.jwt_secret, "b8Ym3xNq7Pz5Av9Kc2Rh6Dt4Wj1Fse0L");
        assert_eq!(cfg.redis_url, "redis://localhost:6379/0");
        assert_eq!(cfg.admin_jwt_secret, "m9Vq2Bs7Hk4Xa6Rc1Zn8Pw3Dt5Jf0LeY");
    }

    #[test]
    fn invalid_ports_are_rejected() {
        for port in ["not-a-number", "70000", "0"] {
            let mut input = valid_baseline();
            input.push(("PORT", port));
            assert!(parse(&input).is_err(), "应拒绝非法 PORT {port:?}");
        }
    }

    #[test]
    fn each_required_setting_is_rejected_when_missing() {
        for (key, field) in [
            ("DATABASE_URL", "database_url"),
            ("JWT_SECRET", "jwt_secret"),
            ("REDIS_URL", "redis_url"),
            ("ADMIN_JWT_SECRET", "admin_jwt_secret"),
        ] {
            let mut input = valid_baseline();
            input.retain(|(name, _)| *name != key);
            assert_eq!(
                parse(&input).unwrap_err(),
                envy::Error::MissingValue(field),
                "{key} must be required"
            );
        }
    }

    #[test]
    fn admin_jwt_secret_must_differ_from_jwt_secret() {
        // 加固（admin-design.md §4，用户拍板 2026-07-19）：两把密钥相同 = per-realm 隔离
        // 塌掉一半（只剩 aud 校验一道墙），而「复制粘贴同一串」恰是最易犯的部署失误——
        // 解析后校验，相同则启动即失败。
        let input = [
            ("DATABASE_URL", "postgres://localhost/tsz"),
            ("JWT_SECRET", "b8Ym3xNq7Pz5Av9Kc2Rh6Dt4Wj1Fse0L"),
            ("REDIS_URL", "redis://localhost:6379/0"),
            ("ADMIN_JWT_SECRET", "b8Ym3xNq7Pz5Av9Kc2Rh6Dt4Wj1Fse0L"),
        ];
        assert!(
            parse(&input).is_err(),
            "ADMIN_JWT_SECRET 与 JWT_SECRET 相同应解析失败（密钥必须分离）"
        );
    }

    #[test]
    fn jwt_secrets_reject_weak_values_for_both_realms() {
        for field in ["JWT_SECRET", "ADMIN_JWT_SECRET"] {
            for secret in [
                "",
                "secret",
                "admin-secret",
                &"ab".repeat(15),
                &format!("{}c", "ab".repeat(15)),
                &format!("{} c", "ab".repeat(16)),
                "REPLACE-WITH-A-RANDOM-USER-JWT-SECRET",
                "replace-with-a-random-user-jwt-secret",
                "replace-with-a-random-admin-jwt-secret",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "                                ",
            ] {
                let mut input = valid_baseline();
                input.iter_mut().find(|(key, _)| *key == field).unwrap().1 = secret;
                let error = parse(&input).expect_err("weak JWT secret must fail configuration");
                assert!(error.to_string().contains(field));
                if !secret.is_empty() {
                    assert!(!error.to_string().contains(secret), "do not expose secrets");
                }
            }
        }
    }

    #[test]
    fn jwt_secret_length_is_measured_in_bytes() {
        let mut input = valid_baseline();
        input
            .iter_mut()
            .find(|(key, _)| *key == "JWT_SECRET")
            .unwrap()
            .1 = "a1b2c3d4e5f6g7h8i9j0k1l2m3n4opé";
        let config = parse(&input).expect("32-byte value should be accepted");
        assert_eq!(config.jwt_secret.len(), 32);
    }

    #[test]
    fn admin_ttls_fall_back_to_defaults() {
        // admin 双 TTL 默认值（admin-design.md §13）：access 15 分钟；
        // refresh 7 天——注意语义是绝对上限非滑动（Q8），轮换不续期。
        let input = valid_baseline();
        let cfg = parse(&input).expect("必填项齐全应能解析");
        assert_eq!(
            cfg.admin_access_ttl_minutes, 15,
            "省略时 admin access TTL 默认 15 分钟"
        );
        assert_eq!(
            cfg.admin_refresh_ttl_days, 7,
            "省略时 admin refresh TTL 默认 7 天（绝对上限）"
        );
    }

    #[test]
    fn explicit_admin_ttls_override_defaults() {
        let mut input = valid_baseline();
        input.push(("ADMIN_ACCESS_TTL_MINUTES", "30"));
        input.push(("ADMIN_REFRESH_TTL_DAYS", "14"));

        let cfg = parse(&input).expect("字段齐全应能解析");

        assert_eq!(cfg.admin_access_ttl_minutes, 30, "显式值应覆盖默认");
        assert_eq!(cfg.admin_refresh_ttl_days, 14, "显式值应覆盖默认");
    }

    #[test]
    fn object_storage_is_disabled_when_no_space_is_declared() {
        let cfg = parse(&valid_baseline()).expect("核心必填项齐全应能解析");

        assert!(cfg.object_storage.is_empty(), "默认不得启用远端对象存储");
    }

    #[test]
    fn explicit_object_storage_space_requires_a_complete_configuration() {
        let mut input = valid_baseline();
        input.push(("OBJECT_STORAGE_SPACES", "avatars"));

        let error = parse(&input).expect_err("声明空间但缺少连接与策略字段应启动失败");

        assert!(
            error.to_string().contains("BACKEND"),
            "错误应指出缺失字段且不回显配置值"
        );
    }

    #[test]
    fn complete_object_storage_space_is_attached_to_application_config() {
        let mut input = valid_baseline();
        input.extend([
            ("OBJECT_STORAGE_SPACES", "avatars"),
            ("OBJECT_STORAGE_AVATARS_BACKEND", "oss"),
            (
                "OBJECT_STORAGE_AVATARS_OSS_ENDPOINT",
                "https://oss-cn-hangzhou.aliyuncs.com",
            ),
            ("OBJECT_STORAGE_AVATARS_OSS_REGION", "cn-hangzhou"),
            ("OBJECT_STORAGE_AVATARS_OSS_BUCKET", "tsz-avatars"),
            ("OBJECT_STORAGE_AVATARS_OSS_ROOT", "/avatars"),
            ("OBJECT_STORAGE_AVATARS_OSS_ACCESS_KEY_ID", "test-key-id"),
            (
                "OBJECT_STORAGE_AVATARS_OSS_ACCESS_KEY_SECRET",
                "test-key-secret",
            ),
            ("OBJECT_STORAGE_AVATARS_PRIVACY", "private"),
            ("OBJECT_STORAGE_AVATARS_MAX_OBJECT_SIZE_BYTES", "5242880"),
            ("OBJECT_STORAGE_AVATARS_PRESIGN_TTL_SECONDS", "300"),
            ("OBJECT_STORAGE_AVATARS_CACHE_CONTROL", "none"),
        ]);

        input.push((
            "AVATAR_PUBLIC_BASE_URL",
            "https://api.example/api/v1/avatars",
        ));
        let cfg = parse(&input).expect("完整对象存储配置应接入应用配置");

        assert_eq!(cfg.object_storage.len(), 1);
    }

    #[test]
    fn env_key_is_case_insensitive() {
        // envy 把键统一小写化后匹配字段名，用小写键验证这一行为。
        // 备齐全部必填项（含 redis_url），否则会因缺项报错而非验证到大小写匹配。
        let input = [
            ("database_url", "postgres://localhost/tsz"),
            ("jwt_secret", "b8Ym3xNq7Pz5Av9Kc2Rh6Dt4Wj1Fse0L"),
            ("redis_url", "redis://localhost:6379/0"),
            ("admin_jwt_secret", "m9Vq2Bs7Hk4Xa6Rc1Zn8Pw3Dt5Jf0LeY"),
        ];
        let cfg = parse(&input).expect("小写键也应能匹配到字段");
        assert_eq!(cfg.database_url, "postgres://localhost/tsz");
    }

    #[test]
    fn smart_lexicon_v3_flags_default_to_disabled() {
        let cfg = parse(&valid_baseline()).expect("核心必填项齐全应能解析");

        assert_eq!(
            smart_lexicon_v3_flag_values(cfg.smart_lexicon_v3_flags),
            [false; 5],
            "未配置时六项 V3 能力必须全部关闭"
        );
        assert!(
            !cfg.smart_lexicon_v3_flags.sentence_associations,
            "Pending 例句关联是新增写能力，未显式配置时必须关闭"
        );
        assert!(
            !cfg.smart_lexicon_v3_flags.sentence_target_discovery,
            "一键发现会改变发布自动关联边界，未显式配置时必须关闭"
        );
        assert!(!cfg.smart_lexicon_v3_flags.draft_relation_prebinding);
    }

    #[test]
    fn smart_lexicon_v3_flags_parse_each_explicit_boolean() {
        let mut enabled = valid_baseline();
        enabled.extend([
            ("SMART_LEXICON_V3_READ", "true"),
            ("SMART_LEXICON_V3_CREATE", "true"),
            ("SMART_LEXICON_V3_EDIT", "true"),
            ("SMART_LEXICON_V3_PUBLISH", "true"),
            ("SMART_LEXICON_V3_PROJECTION", "true"),
            ("SMART_LEXICON_V3_SENTENCE_ASSOCIATIONS", "true"),
            ("SMART_LEXICON_V3_SENTENCE_TARGET_DISCOVERY", "true"),
            ("SMART_LEXICON_V3_DRAFT_RELATION_PREBINDING", "true"),
            ("SMART_LEXICON_V3_SENSE_COMPONENT_USAGES", "true"),
        ]);
        let enabled = parse(&enabled).expect("显式 true 应能解析");
        assert_eq!(
            smart_lexicon_v3_flag_values(enabled.smart_lexicon_v3_flags),
            [true; 5]
        );
        assert!(enabled.smart_lexicon_v3_flags.sentence_associations);
        assert!(enabled.smart_lexicon_v3_flags.sentence_target_discovery);
        assert!(enabled.smart_lexicon_v3_flags.draft_relation_prebinding);

        let mut disabled = valid_baseline();
        disabled.extend([
            ("SMART_LEXICON_V3_READ", "false"),
            ("SMART_LEXICON_V3_CREATE", "false"),
            ("SMART_LEXICON_V3_EDIT", "false"),
            ("SMART_LEXICON_V3_PUBLISH", "false"),
            ("SMART_LEXICON_V3_PROJECTION", "false"),
            ("SMART_LEXICON_V3_SENTENCE_ASSOCIATIONS", "false"),
            ("SMART_LEXICON_V3_SENTENCE_TARGET_DISCOVERY", "false"),
            ("SMART_LEXICON_V3_DRAFT_RELATION_PREBINDING", "false"),
            ("SMART_LEXICON_V3_SENSE_COMPONENT_USAGES", "false"),
        ]);
        let disabled = parse(&disabled).expect("显式 false 应能解析");

        assert_eq!(
            smart_lexicon_v3_flag_values(disabled.smart_lexicon_v3_flags),
            [false; 5]
        );
        assert!(!disabled.smart_lexicon_v3_flags.sentence_associations);
        assert!(!disabled.smart_lexicon_v3_flags.sentence_target_discovery);
        assert!(!disabled.smart_lexicon_v3_flags.draft_relation_prebinding);
    }

    #[test]
    fn smart_lexicon_v3_flags_reject_non_boolean_values() {
        let mut input = valid_baseline();
        input.push(("SMART_LEXICON_V3_CREATE", "1"));

        assert!(
            parse(&input).is_err(),
            "功能开关只接受明确的 true/false，不接受 1 等模糊值"
        );
    }
}
