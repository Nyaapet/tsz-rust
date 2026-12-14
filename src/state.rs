use chrono::Duration;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration as StdDuration;
use uuid::Uuid;

use crate::{
    auth::{Realm, TokenManager},
    config::SmartLexiconV3Flags,
    lexicon::surface_policy::SurfacePolicyStore,
    otp::{sender::OtpSender, service::OtpService, store::OtpStore},
    platform::storage::StorageRegistry,
    speech::SpeechProvider,
};
use axum::extract::FromRef;

#[derive(Clone)]
pub struct AppState {
    pub interface_languages: crate::i18n::InterfaceLanguages,
    pub opencode: Option<Arc<crate::admin::opencode::OpenCodeConfig>>,
    pub(crate) lexicon_probe: Arc<crate::lexicon_next::generation::CapabilityProbe>,
    pub vocabulary_agent: Option<Arc<crate::question_bank::worker::AgentConfig>>,
    pub multiselect_review_enabled: bool,
    pub private_recommendations_enabled: bool,
    pub private_recommendations_run_id: Option<String>,
    pub class_name_suggestions_shared: bool,
    pub lexicon_next_sentence_publication_required: bool,
    pub lexicon_next_example_review_required: bool,
    pub lexicon_next_entry_assistant_enabled: bool,
    pub pool: PgPool,
    pub token_manager: Arc<TokenManager>,
    pub admin_token_manager: Arc<TokenManager>,
    pub(crate) related_search_cursor_key: Arc<[u8]>,
    pub refresh_ttl: Duration,
    pub admin_refresh_ttl: Duration,
    pub redis: deadpool_redis::Pool,
    pub(crate) login_throttle_prefix: String,
    pub(crate) surface_policy_prefix: String,
    pub otp_service: Arc<OtpService>,
    pub cookie_secure: bool,
    pub invitation_reward_amount: Option<i64>,
    pub login_reward_enabled: bool,
    pub learning_memory_enabled: bool,
    pub(crate) handwriting: Option<Arc<crate::learning_tasks::handwriting::InkRecognizer>>,
    pub(crate) translation_reviewer: Option<Arc<crate::learning_tasks::translation::Reviewer>>,
    pub object_storage: StorageRegistry,
    pub test_resources: Option<Arc<crate::test_resources::TestResourcesConfig>>,
    pub test_resource_purge_enabled: bool,
    pub avatar_public_base_url: Option<String>,
    pub speech_provider: Option<Arc<dyn SpeechProvider>>,
    pub follow_along_speech: Option<Arc<crate::speech::follow_along::FollowAlongSpeech>>,
    pub smart_lexicon_v3_flags: SmartLexiconV3Flags,
}

impl AppState {
    #[doc(hidden)]
    pub fn with_go_translation_reviewer_for_test(mut self, endpoint: &str) -> Self {
        self.translation_reviewer = Some(Arc::new(
            crate::learning_tasks::translation::Reviewer::new_go_decision(
                endpoint,
                "gemini-decision-1".into(),
                "go-decision-fixture-token".into(),
            )
            .expect("valid test Go Decision reviewer"),
        ));
        self
    }

    #[doc(hidden)]
    pub fn with_opencode_translation_pool_for_test(mut self, endpoint: &str, models: &str) -> Self {
        self.translation_reviewer = Some(Arc::new(
            crate::learning_tasks::translation::Reviewer::new_opencode_pool(
                models,
                "opencode-translation-fixture-token".into(),
                Some(endpoint),
            )
            .expect("valid test OpenCode translation pool"),
        ));
        self
    }

    #[doc(hidden)]
    pub fn with_translation_reviewer_for_test(mut self, endpoint: &str) -> Self {
        self.translation_reviewer = Some(Arc::new(
            crate::learning_tasks::translation::Reviewer::new(
                endpoint,
                "translation-fixture".into(),
                None,
            )
            .expect("valid test translation reviewer"),
        ));
        self
    }

    #[doc(hidden)]
    pub fn surface_policy_store_for_test(&self) -> SurfacePolicyStore {
        SurfacePolicyStore::with_prefix(self.redis.clone(), self.surface_policy_prefix.clone())
    }

    /// 集成测试用（**不关心 Redis** 的测试走这个）：塞 dummy TokenManager + 默认 TTL，
    /// 内部用默认串建一个**惰性** redis pool。deadpool 惰性建连——只要测试不真正触达
    /// Redis 就不会发起连接，故这类测试无需本地跑 Redis，也不必在调用处构造 pool。
    pub fn for_test(pool: PgPool) -> Self {
        let redis_url = std::env::var("TEST_REDIS_URL")
            .unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_owned());
        let redis = deadpool_redis::Config::from_url(redis_url)
            .create_pool(Some(deadpool_redis::Runtime::Tokio1))
            .expect("测试 redis pool 应能创建（惰性，不立即连接）");
        Self::for_test_with_redis(pool, redis)
    }

    #[doc(hidden)]
    pub fn for_test_with_smart_lexicon_v3_flags(pool: PgPool, flags: SmartLexiconV3Flags) -> Self {
        Self::for_test(pool).with_smart_lexicon_v3_flags_for_test(flags)
    }

    #[doc(hidden)]
    pub fn with_smart_lexicon_v3_flags_for_test(mut self, flags: SmartLexiconV3Flags) -> Self {
        self.smart_lexicon_v3_flags = flags;
        self
    }

    /// 需要**注入特定 redis pool** 的测试用——如 readyz 的「Redis 宕机」场景要塞一个
    /// 指向死地址的 pool 来验证探活会失败。
    pub fn for_test_with_redis(pool: PgPool, redis: deadpool_redis::Pool) -> Self {
        let test_id = Uuid::now_v7();
        // 唯一前缀隔离——每个 for_test 的 OtpService 独享 keyspace，可并行、不串号。
        let otp_service = Arc::new(OtpService::new(
            OtpStore::with_prefix(redis.clone(), format!("test:{test_id}:")),
            OtpSender::Mock,
            StdDuration::from_secs(60),  // cooldown（>0，好测 429）
            10,                          // daily_limit
            StdDuration::from_secs(300), // ttl
            5,                           // max_attempts
        ));
        Self {
            interface_languages: Default::default(),
            pool,
            token_manager: Arc::new(TokenManager::new(
                "test-secret",
                Realm::Web,
                Duration::minutes(15),
            )),
            admin_token_manager: Arc::new(TokenManager::new(
                "test-admin-secret",
                Realm::Admin,
                Duration::minutes(15),
            )),
            related_search_cursor_key: Arc::from(b"test-related-search-cursor-key".as_slice()),
            refresh_ttl: Duration::days(30),
            admin_refresh_ttl: Duration::days(7),
            redis,
            login_throttle_prefix: format!("test:{test_id}:auth:login:"),
            surface_policy_prefix: format!("test:{test_id}:lexicon:surface-policy:"),
            otp_service,
            cookie_secure: false,
            invitation_reward_amount: None,
            login_reward_enabled: false,
            learning_memory_enabled: false,
            handwriting: None,
            translation_reviewer: None,
            object_storage: StorageRegistry::empty(),
            test_resources: None,
            test_resource_purge_enabled: false,
            avatar_public_base_url: None,
            speech_provider: None,
            follow_along_speech: None,
            smart_lexicon_v3_flags: SmartLexiconV3Flags::all_disabled(),
            lexicon_probe: Default::default(),
            vocabulary_agent: None,
            multiselect_review_enabled: false,
            private_recommendations_enabled: false,
            private_recommendations_run_id: None,
            lexicon_next_sentence_publication_required: false,
            lexicon_next_example_review_required: false,
            lexicon_next_entry_assistant_enabled: false,
            class_name_suggestions_shared: false,
            opencode: None,
        }
    }

    /// 测试用：返回 `(AppState, OtpStore)`，二者共享**同一 OTP keyspace**（同 key 前缀）。
    /// 供 verify 编排的集成测试（如 login-otp）——先用返回的 `store` 注入一枚**已知** code，
    /// 再驱动 handler 走真实 `verify`。这里保留注入能力，以便测试任意验证码与异常分支，
    /// 不与 `OtpSender::Mock` 当前使用的固定码耦合。
    pub fn for_test_with_otp_store(pool: PgPool) -> (Self, OtpStore) {
        let mut state = Self::for_test(pool);
        let prefix = format!("test:{}:", Uuid::now_v7());
        // 同一 prefix 造两个 handle：store 给测试注入码、service 给 handler verify——同 keyspace 才对得上。
        let store = OtpStore::with_prefix(state.redis.clone(), prefix.clone());
        state.otp_service = Arc::new(OtpService::new(
            OtpStore::with_prefix(state.redis.clone(), prefix),
            OtpSender::Mock,
            StdDuration::from_secs(60),
            10,
            StdDuration::from_secs(300),
            5,
        ));
        (state, store)
    }
}

// 让只要 pool 的老 handler（healthz/readyz/register）继续用 State<PgPool>，不用改
impl FromRef<AppState> for PgPool {
    fn from_ref(state: &AppState) -> Self {
        state.pool.clone()
    }
}

impl FromRef<AppState> for deadpool_redis::Pool {
    fn from_ref(state: &AppState) -> Self {
        state.redis.clone()
    }
}

impl FromRef<AppState> for StorageRegistry {
    fn from_ref(state: &AppState) -> Self {
        state.object_storage.clone()
    }
}

#[cfg(test)]
mod tests {
    use sqlx::postgres::PgPoolOptions;

    use super::*;

    fn lazy_pool() -> PgPool {
        PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@127.0.0.1/tsz_rust")
            .expect("测试数据库 pool 应可惰性创建")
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

    #[tokio::test]
    async fn test_state_defaults_every_smart_lexicon_v3_flag_to_disabled() {
        let (otp_state, _) = AppState::for_test_with_otp_store(lazy_pool());
        for state in [AppState::for_test(lazy_pool()), otp_state] {
            assert_eq!(
                smart_lexicon_v3_flag_values(state.smart_lexicon_v3_flags),
                [false; 5]
            );
            assert!(!state.smart_lexicon_v3_flags.draft_relation_prebinding);
        }
    }

    #[tokio::test]
    async fn test_state_can_enable_every_smart_lexicon_v3_flag() {
        let state = AppState::for_test_with_smart_lexicon_v3_flags(
            lazy_pool(),
            SmartLexiconV3Flags::all_enabled(),
        );

        assert_eq!(
            smart_lexicon_v3_flag_values(state.smart_lexicon_v3_flags),
            [true; 5]
        );
        assert!(state.smart_lexicon_v3_flags.draft_relation_prebinding);
    }

    #[tokio::test]
    async fn test_state_builder_accepts_a_specific_smart_lexicon_v3_flag_set() {
        let flags = SmartLexiconV3Flags {
            read: true,
            edit: true,
            ..SmartLexiconV3Flags::all_disabled()
        };
        let state = AppState::for_test(lazy_pool()).with_smart_lexicon_v3_flags_for_test(flags);

        assert_eq!(state.smart_lexicon_v3_flags, flags);
    }
}
