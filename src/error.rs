use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use std::{error::Error, fmt};
use utoipa::ToSchema;

/// 对外稳定的机器错误码。前端应依据 code 分支，不能匹配展示文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    InvalidJson,
    InvalidRequestBody,
    InvalidQuery,
    InvalidPathParameter,
    PayloadTooLarge,
    InvalidFormType,
    FormTypeNotFound,
    FormTypeConflict,
    FormTypeInUse,
    FormTypeRequired,
    InvalidPartOfSpeech,
    InvalidHeadword,
    UnsupportedLanguage,
    CapabilityUnavailable,
    UnsupportedSchemaVersion,
    InvalidPhone,
    InvalidEmail,
    InvalidIdentifier,
    InvalidPassword,
    PasswordMissing,
    PasswordTooShort,
    PasswordTooLong,
    PasswordTooWeak,
    PasswordCompromised,
    PasswordUnchanged,
    InvalidDisplayName,
    InvalidOtpCode,
    InvalidInvitationCode,
    LearningTaskConflict,
    FollowAlongAttemptInProgress,
    LearningRunUnavailable,
    LearningSettingsRequired,
    LearningSettingsAlreadyInitialized,
    LearningInsufficientQuestions,
    LearningAlreadyAnswered,
    HandwritingRateLimited,
    WordListConflict,
    WordListTipLimit,
    WordListAudioCostChanged,
    AccountDeletionUnsettledAudio,
    WordListEntryUnavailable,
    InvalidCredentials,
    InvalidToken,
    InvalidRefreshToken,
    UserNotFound,
    AdminNotFound,
    AccountDisabled,
    AccountLocked,
    MustChangePassword,
    Forbidden,
    PhoneBindingRequired,
    PhoneUnbindForbidden,
    OtpRateLimited,
    DictionaryFeedbackRateLimited,
    DictionaryFeedbackConflict,
    OtpUnavailable,
    ClassCodeRateLimited,
    ClassNameSuggestionsRateLimited,
    LearningStartBusy,
    LoginRateLimited,
    LoginUnavailable,
    CoinInvalidAmount,
    CoinAccountUnavailable,
    CoinWalletUnavailable,
    CoinInsufficientBalance,
    CoinIdempotencyConflict,
    CoinSourceConflict,
    CoinReversalInvalid,
    AccountDeletionUpgradeRequired,
    AccountDeletionConsentRequired,
    AccountDeletionConsentOutdated,
    AccountDeletionBalanceChanged,
    AccountDeletionPending,
    AccountDeletionExpired,
    AccountDeletionChannelUnavailable,
    InvalidAccountDeletionCode,
    PasswordHashUnavailable,
    UserAlreadyExists,
    PhoneAlreadyRegistered,
    PartOfSpeechNotFound,
    SubPartOfSpeechNotFound,
    PartOfSpeechConflict,
    SubPartOfSpeechConflict,
    TaxonomyConflict,
    AnnotationConflict,
    RevisionConflict,
    PreA1Unavailable,
    CefrLevelLocked,
    ReferenceConflict,
    RelationPrebindingFanoutExceeded,
    StableNodeIdChanged,
    FormReferenceConflict,
    InboundReferenceConflict,
    DetectionMismatch,
    DetectionExpired,
    DuplicateWord,
    SurfaceMatchAcknowledgementRequired,
    SurfaceMatchesChanged,
    SurfaceMatchSnapshotExpired,
    SurfacePolicyChanged,
    ExactHeadwordCreationTemporarilyDisabled,
    MultipleActiveExactHeadwordPublicationsNotEnabled,
    IdempotencyConflict,
    StepNotReachable,
    ValidationFailed,
    SmartLexiconV3StorageUnavailable,
    SmartLexiconV3DetectionUnavailable,
    DownstreamConfirmationRequired,
    EntryArchived,
    EntryNotDeletable,
    EntryDeleteForbidden,
    EntryEditForbidden,
    EntryAnnotationForbidden,
    EntryHasInboundPreboundRelations,
    EntryHasInboundPublicationRefs,
    EntryHasUnavailablePublicationRefs,
    WordNotFound,
    SentenceNotFound,
    SentenceAssociationsUnresolved,
    SentenceAssociationClientUpgradeRequired,
    FormContentsClientUpgradeRequired,
    PendingSentenceAssociationNotFound,
    PendingSentenceAssociationClaimed,
    PublicationNotFound,
    PartOfSpeechInUse,
    SubPartOfSpeechInUse,
    SubPartOfSpeechNotAllowed,
    PartOfSpeechHasSubParts,
    PartOfSpeechHasFormTypes,
    InvalidSpeechPreview,
    SpeechVoiceNotFound,
    SpeechPreviewInProgress,
    SpeechProviderUnavailable,
    SpeechRateLimited,
    LexiconAssistantRateLimited,
    SpeechStorageUnavailable,
    UnsupportedAudioContentType,
    AudioFileTooLarge,
    AudioUploadNotCompleted,
    InvalidAudioKey,
    AudioStorageNotConfigured,
    UnsupportedAvatarContentType,
    InvalidAvatarSize,
    AvatarInvalidImage,
    AvatarFileTooLarge,
    InvalidAvatarKey,
    AvatarUploadNotCompleted,
    AvatarUploadRateLimited,
    AvatarStorageNotConfigured,
    AvatarStorageUnavailable,
    AudioAssetNotFound,
    ServiceUnavailable,
    InternalError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorDescriptor {
    pub slug: &'static str,
    pub title: &'static str,
    pub default_status: StatusCode,
}

impl ErrorCode {
    pub const ALL: [Self; 153] = [
        Self::NotFound,
        Self::InvalidJson,
        Self::InvalidRequestBody,
        Self::InvalidQuery,
        Self::InvalidPathParameter,
        Self::PayloadTooLarge,
        Self::InvalidFormType,
        Self::FormTypeNotFound,
        Self::FormTypeConflict,
        Self::FormTypeInUse,
        Self::FormTypeRequired,
        Self::InvalidPartOfSpeech,
        Self::InvalidHeadword,
        Self::UnsupportedLanguage,
        Self::CapabilityUnavailable,
        Self::UnsupportedSchemaVersion,
        Self::InvalidPhone,
        Self::InvalidEmail,
        Self::InvalidIdentifier,
        Self::InvalidPassword,
        Self::PasswordMissing,
        Self::PasswordTooShort,
        Self::PasswordTooLong,
        Self::PasswordTooWeak,
        Self::PasswordCompromised,
        Self::PasswordUnchanged,
        Self::InvalidDisplayName,
        Self::InvalidOtpCode,
        Self::InvalidInvitationCode,
        Self::LearningTaskConflict,
        Self::FollowAlongAttemptInProgress,
        Self::LearningRunUnavailable,
        Self::LearningSettingsRequired,
        Self::LearningSettingsAlreadyInitialized,
        Self::LearningInsufficientQuestions,
        Self::LearningAlreadyAnswered,
        Self::WordListConflict,
        Self::WordListTipLimit,
        Self::WordListAudioCostChanged,
        Self::AccountDeletionUnsettledAudio,
        Self::WordListEntryUnavailable,
        Self::InvalidCredentials,
        Self::InvalidToken,
        Self::InvalidRefreshToken,
        Self::UserNotFound,
        Self::AdminNotFound,
        Self::AccountDisabled,
        Self::AccountLocked,
        Self::MustChangePassword,
        Self::Forbidden,
        Self::PhoneBindingRequired,
        Self::PhoneUnbindForbidden,
        Self::OtpRateLimited,
        Self::DictionaryFeedbackRateLimited,
        Self::DictionaryFeedbackConflict,
        Self::OtpUnavailable,
        Self::ClassCodeRateLimited,
        Self::ClassNameSuggestionsRateLimited,
        Self::LearningStartBusy,
        Self::LoginRateLimited,
        Self::LoginUnavailable,
        Self::CoinInvalidAmount,
        Self::CoinAccountUnavailable,
        Self::CoinWalletUnavailable,
        Self::CoinInsufficientBalance,
        Self::CoinIdempotencyConflict,
        Self::CoinSourceConflict,
        Self::CoinReversalInvalid,
        Self::AccountDeletionUpgradeRequired,
        Self::AccountDeletionConsentRequired,
        Self::AccountDeletionConsentOutdated,
        Self::AccountDeletionBalanceChanged,
        Self::AccountDeletionPending,
        Self::AccountDeletionExpired,
        Self::AccountDeletionChannelUnavailable,
        Self::InvalidAccountDeletionCode,
        Self::PasswordHashUnavailable,
        Self::UserAlreadyExists,
        Self::PhoneAlreadyRegistered,
        Self::PartOfSpeechNotFound,
        Self::SubPartOfSpeechNotFound,
        Self::PartOfSpeechConflict,
        Self::SubPartOfSpeechConflict,
        Self::TaxonomyConflict,
        Self::AnnotationConflict,
        Self::RevisionConflict,
        Self::PreA1Unavailable,
        Self::CefrLevelLocked,
        Self::ReferenceConflict,
        Self::RelationPrebindingFanoutExceeded,
        Self::StableNodeIdChanged,
        Self::FormReferenceConflict,
        Self::InboundReferenceConflict,
        Self::DetectionMismatch,
        Self::DetectionExpired,
        Self::DuplicateWord,
        Self::SurfaceMatchAcknowledgementRequired,
        Self::SurfaceMatchesChanged,
        Self::SurfaceMatchSnapshotExpired,
        Self::SurfacePolicyChanged,
        Self::ExactHeadwordCreationTemporarilyDisabled,
        Self::MultipleActiveExactHeadwordPublicationsNotEnabled,
        Self::IdempotencyConflict,
        Self::StepNotReachable,
        Self::ValidationFailed,
        Self::SmartLexiconV3StorageUnavailable,
        Self::SmartLexiconV3DetectionUnavailable,
        Self::DownstreamConfirmationRequired,
        Self::EntryArchived,
        Self::EntryNotDeletable,
        Self::EntryDeleteForbidden,
        Self::EntryEditForbidden,
        Self::EntryAnnotationForbidden,
        Self::EntryHasInboundPreboundRelations,
        Self::EntryHasInboundPublicationRefs,
        Self::EntryHasUnavailablePublicationRefs,
        Self::WordNotFound,
        Self::SentenceNotFound,
        Self::SentenceAssociationsUnresolved,
        Self::SentenceAssociationClientUpgradeRequired,
        Self::FormContentsClientUpgradeRequired,
        Self::PendingSentenceAssociationNotFound,
        Self::PendingSentenceAssociationClaimed,
        Self::PublicationNotFound,
        Self::PartOfSpeechInUse,
        Self::SubPartOfSpeechInUse,
        Self::SubPartOfSpeechNotAllowed,
        Self::PartOfSpeechHasSubParts,
        Self::PartOfSpeechHasFormTypes,
        Self::InvalidSpeechPreview,
        Self::SpeechVoiceNotFound,
        Self::SpeechPreviewInProgress,
        Self::SpeechProviderUnavailable,
        Self::SpeechRateLimited,
        Self::LexiconAssistantRateLimited,
        Self::SpeechStorageUnavailable,
        Self::UnsupportedAudioContentType,
        Self::AudioFileTooLarge,
        Self::AudioUploadNotCompleted,
        Self::InvalidAudioKey,
        Self::AudioStorageNotConfigured,
        Self::UnsupportedAvatarContentType,
        Self::InvalidAvatarSize,
        Self::AvatarInvalidImage,
        Self::AvatarFileTooLarge,
        Self::InvalidAvatarKey,
        Self::AvatarUploadNotCompleted,
        Self::AvatarUploadRateLimited,
        Self::AvatarStorageNotConfigured,
        Self::AvatarStorageUnavailable,
        Self::AudioAssetNotFound,
        Self::ServiceUnavailable,
        Self::InternalError,
    ];

    pub const fn descriptor(self) -> ErrorDescriptor {
        let (slug, title, default_status) = match self {
            Self::UnsupportedAvatarContentType => (
                "unsupported_avatar_content_type",
                "Unsupported avatar content type",
                StatusCode::BAD_REQUEST,
            ),
            Self::InvalidAvatarSize => (
                "invalid_avatar_size",
                "Invalid avatar size",
                StatusCode::BAD_REQUEST,
            ),
            Self::AvatarInvalidImage => (
                "avatar_invalid_image",
                "Invalid avatar image",
                StatusCode::BAD_REQUEST,
            ),
            Self::AvatarFileTooLarge => (
                "avatar_file_too_large",
                "Avatar file too large",
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            Self::InvalidAvatarKey => (
                "invalid_avatar_key",
                "Invalid avatar key",
                StatusCode::BAD_REQUEST,
            ),
            Self::AvatarUploadNotCompleted => (
                "avatar_upload_not_completed",
                "Avatar upload not completed",
                StatusCode::CONFLICT,
            ),
            Self::AvatarUploadRateLimited => (
                "avatar_upload_rate_limited",
                "Avatar upload rate limited",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::AvatarStorageNotConfigured => (
                "avatar_storage_not_configured",
                "Avatar storage not configured",
                StatusCode::NOT_IMPLEMENTED,
            ),
            Self::AvatarStorageUnavailable => (
                "avatar_storage_unavailable",
                "Avatar storage unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::NotFound => ("not_found", "Resource not found", StatusCode::NOT_FOUND),
            Self::InvalidJson => ("invalid_json", "Invalid JSON", StatusCode::BAD_REQUEST),
            Self::InvalidRequestBody => (
                "invalid_request_body",
                "Invalid request body",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::InvalidQuery => ("invalid_query", "Invalid query", StatusCode::BAD_REQUEST),
            Self::InvalidPathParameter => (
                "invalid_path_parameter",
                "Invalid path parameter",
                StatusCode::BAD_REQUEST,
            ),
            Self::PayloadTooLarge => (
                "payload_too_large",
                "Payload too large",
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            Self::InvalidFormType => (
                "invalid_form_type",
                "Invalid form type",
                StatusCode::BAD_REQUEST,
            ),
            Self::FormTypeNotFound => (
                "form_type_not_found",
                "Form type not found",
                StatusCode::NOT_FOUND,
            ),
            Self::FormTypeConflict => (
                "form_type_conflict",
                "Form type conflict",
                StatusCode::CONFLICT,
            ),
            Self::FormTypeInUse => ("form_type_in_use", "Form type in use", StatusCode::CONFLICT),
            Self::FormTypeRequired => (
                "form_type_required",
                "Form type required",
                StatusCode::CONFLICT,
            ),
            Self::InvalidPartOfSpeech => (
                "invalid_part_of_speech",
                "Invalid part of speech",
                StatusCode::BAD_REQUEST,
            ),
            Self::InvalidHeadword => (
                "invalid_headword",
                "Invalid headword",
                StatusCode::BAD_REQUEST,
            ),
            Self::UnsupportedLanguage => (
                "unsupported_language",
                "Unsupported language",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::UnsupportedSchemaVersion => (
                "unsupported_schema_version",
                "Unsupported schema version",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::InvalidPhone => ("invalid_phone", "Invalid phone", StatusCode::BAD_REQUEST),
            Self::InvalidEmail => ("invalid_email", "Invalid email", StatusCode::BAD_REQUEST),
            Self::InvalidIdentifier => (
                "invalid_identifier",
                "Invalid identifier",
                StatusCode::BAD_REQUEST,
            ),
            Self::InvalidPassword => (
                "invalid_password",
                "Invalid password",
                StatusCode::BAD_REQUEST,
            ),
            Self::PasswordMissing => (
                "password_missing",
                "Password missing",
                StatusCode::BAD_REQUEST,
            ),
            Self::PasswordTooShort => (
                "password_too_short",
                "Password too short",
                StatusCode::BAD_REQUEST,
            ),
            Self::PasswordTooLong => (
                "password_too_long",
                "Password too long",
                StatusCode::BAD_REQUEST,
            ),
            Self::PasswordTooWeak => (
                "password_too_weak",
                "Password too weak",
                StatusCode::BAD_REQUEST,
            ),
            Self::PasswordCompromised => (
                "password_compromised",
                "Password compromised",
                StatusCode::BAD_REQUEST,
            ),
            Self::PasswordUnchanged => (
                "password_unchanged",
                "Password unchanged",
                StatusCode::BAD_REQUEST,
            ),
            Self::InvalidDisplayName => (
                "invalid_display_name",
                "Invalid display name",
                StatusCode::BAD_REQUEST,
            ),
            Self::FollowAlongAttemptInProgress => (
                "follow_along_attempt_in_progress",
                "Follow-along assessment in progress",
                StatusCode::CONFLICT,
            ),
            Self::LearningTaskConflict => (
                "learning_task_conflict",
                "learning_task_conflict",
                StatusCode::CONFLICT,
            ),
            Self::LearningRunUnavailable => (
                "learning_run_unavailable",
                "learning_run_unavailable",
                StatusCode::CONFLICT,
            ),
            Self::LearningSettingsRequired => (
                "learning_settings_required",
                "learning_settings_required",
                StatusCode::CONFLICT,
            ),
            Self::LearningSettingsAlreadyInitialized => (
                "learning_settings_already_initialized",
                "learning_settings_already_initialized",
                StatusCode::CONFLICT,
            ),
            Self::LearningInsufficientQuestions => (
                "learning_insufficient_questions",
                "learning_insufficient_questions",
                StatusCode::CONFLICT,
            ),
            Self::LearningAlreadyAnswered => (
                "learning_already_answered",
                "learning_already_answered",
                StatusCode::CONFLICT,
            ),
            Self::WordListConflict => (
                "word_list_conflict",
                "Word list conflict",
                StatusCode::CONFLICT,
            ),
            Self::WordListTipLimit => (
                "word_list_tip_limit",
                "Word list tip limit reached",
                StatusCode::CONFLICT,
            ),
            Self::WordListAudioCostChanged => (
                "word_list_audio_cost_changed",
                "Word list audio cost changed",
                StatusCode::CONFLICT,
            ),
            Self::AccountDeletionUnsettledAudio => (
                "account_deletion_unsettled_audio",
                "Audio generation or refund is pending",
                StatusCode::CONFLICT,
            ),
            Self::WordListEntryUnavailable => (
                "word_list_entry_unavailable",
                "Word list entry unavailable",
                StatusCode::BAD_REQUEST,
            ),
            Self::InvalidInvitationCode => (
                "invalid_invitation_code",
                "Invalid invitation code",
                StatusCode::BAD_REQUEST,
            ),
            Self::InvalidOtpCode => (
                "invalid_otp_code",
                "Invalid verification code",
                StatusCode::UNAUTHORIZED,
            ),
            Self::InvalidCredentials => (
                "invalid_credentials",
                "Invalid credentials",
                StatusCode::UNAUTHORIZED,
            ),
            Self::InvalidToken => ("invalid_token", "Invalid token", StatusCode::UNAUTHORIZED),
            Self::InvalidRefreshToken => (
                "invalid_refresh_token",
                "Invalid refresh token",
                StatusCode::UNAUTHORIZED,
            ),
            Self::UserNotFound => ("user_not_found", "User not found", StatusCode::UNAUTHORIZED),
            Self::AdminNotFound => (
                "admin_not_found",
                "Administrator not found",
                StatusCode::UNAUTHORIZED,
            ),
            Self::AccountDisabled => (
                "account_disabled",
                "Account disabled",
                StatusCode::FORBIDDEN,
            ),
            Self::AccountLocked => ("account_locked", "Account locked", StatusCode::LOCKED),
            Self::MustChangePassword => (
                "must_change_password",
                "Password change required",
                StatusCode::FORBIDDEN,
            ),
            Self::PhoneBindingRequired => (
                "phone_binding_required",
                "Phone binding required",
                StatusCode::FORBIDDEN,
            ),
            Self::PhoneUnbindForbidden => (
                "phone_unbind_forbidden",
                "Phone cannot be unbound",
                StatusCode::FORBIDDEN,
            ),
            Self::Forbidden => ("forbidden", "Forbidden", StatusCode::FORBIDDEN),
            Self::OtpRateLimited => (
                "otp_rate_limited",
                "Too many verification attempts",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::DictionaryFeedbackRateLimited => (
                "dictionary_feedback_rate_limited",
                "Too many dictionary feedback requests",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::DictionaryFeedbackConflict => (
                "dictionary_feedback_conflict",
                "Dictionary feedback conflict",
                StatusCode::CONFLICT,
            ),
            Self::OtpUnavailable => (
                "otp_unavailable",
                "Verification service unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::ClassCodeRateLimited => (
                "class_code_rate_limited",
                "Too many class code attempts",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::ClassNameSuggestionsRateLimited => (
                "class_name_suggestions_rate_limited",
                "Class name suggestions rate limited",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::LearningStartBusy => (
                "learning_start_busy",
                "Learning starts busy",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::LoginRateLimited => (
                "login_rate_limited",
                "Too many login attempts",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::LoginUnavailable => (
                "login_unavailable",
                "Login service unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::CoinInvalidAmount => (
                "coin_invalid_amount",
                "Invalid coin amount",
                StatusCode::BAD_REQUEST,
            ),
            Self::CoinAccountUnavailable => (
                "coin_account_unavailable",
                "Coin account unavailable",
                StatusCode::CONFLICT,
            ),
            Self::CoinWalletUnavailable => (
                "coin_wallet_unavailable",
                "Coin wallet paused or closed",
                StatusCode::CONFLICT,
            ),
            Self::CoinInsufficientBalance => (
                "coin_insufficient_balance",
                "Insufficient coin balance",
                StatusCode::CONFLICT,
            ),
            Self::CoinIdempotencyConflict => (
                "coin_idempotency_conflict",
                "Coin request conflict",
                StatusCode::CONFLICT,
            ),
            Self::CoinSourceConflict => (
                "coin_source_conflict",
                "Coin event already recorded",
                StatusCode::CONFLICT,
            ),
            Self::CoinReversalInvalid => (
                "coin_reversal_invalid",
                "Invalid manual credit reversal",
                StatusCode::CONFLICT,
            ),
            Self::AccountDeletionUpgradeRequired => (
                "account_deletion_upgrade_required",
                "Account deletion client upgrade required",
                StatusCode::CONFLICT,
            ),
            Self::AccountDeletionConsentRequired => (
                "account_deletion_consent_required",
                "Account deletion consent required",
                StatusCode::BAD_REQUEST,
            ),
            Self::AccountDeletionConsentOutdated => (
                "account_deletion_consent_outdated",
                "Account deletion consent outdated",
                StatusCode::CONFLICT,
            ),
            Self::AccountDeletionBalanceChanged => (
                "account_deletion_balance_changed",
                "Account deletion balance changed",
                StatusCode::CONFLICT,
            ),
            Self::AccountDeletionPending => (
                "account_deletion_pending",
                "Account deletion pending",
                StatusCode::CONFLICT,
            ),
            Self::AccountDeletionExpired => (
                "account_deletion_expired",
                "Account deletion deadline passed",
                StatusCode::CONFLICT,
            ),
            Self::AccountDeletionChannelUnavailable => (
                "account_deletion_channel_unavailable",
                "Account deletion channel unavailable",
                StatusCode::CONFLICT,
            ),
            Self::InvalidAccountDeletionCode => (
                "invalid_account_deletion_code",
                "Invalid account deletion code",
                StatusCode::UNAUTHORIZED,
            ),
            Self::PasswordHashUnavailable => (
                "password_hash_unavailable",
                "Password service unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::UserAlreadyExists => (
                "user_already_exists",
                "User already exists",
                StatusCode::CONFLICT,
            ),
            Self::PhoneAlreadyRegistered => (
                "phone_already_registered",
                "Phone already registered",
                StatusCode::CONFLICT,
            ),
            Self::PartOfSpeechNotFound => (
                "part_of_speech_not_found",
                "Part of speech not found",
                StatusCode::NOT_FOUND,
            ),
            Self::SubPartOfSpeechNotFound => (
                "sub_part_of_speech_not_found",
                "Sub part of speech not found",
                StatusCode::NOT_FOUND,
            ),
            Self::PartOfSpeechConflict => (
                "part_of_speech_conflict",
                "Part of speech conflict",
                StatusCode::CONFLICT,
            ),
            Self::SubPartOfSpeechConflict => (
                "sub_part_of_speech_conflict",
                "Sub part of speech conflict",
                StatusCode::CONFLICT,
            ),
            Self::TaxonomyConflict => (
                "taxonomy_conflict",
                "Taxonomy value conflict",
                StatusCode::CONFLICT,
            ),
            Self::AnnotationConflict => (
                "annotation_conflict",
                "Entry annotation conflict",
                StatusCode::CONFLICT,
            ),
            Self::CapabilityUnavailable => (
                "capability_unavailable",
                "Capability unavailable",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::RevisionConflict => (
                "revision_conflict",
                "Revision conflict",
                StatusCode::CONFLICT,
            ),
            Self::PreA1Unavailable => (
                "pre_a1_unavailable",
                "Pre-A1 is not available",
                StatusCode::CONFLICT,
            ),
            Self::CefrLevelLocked => (
                "cefr_level_locked",
                "CEFR level is locked",
                StatusCode::CONFLICT,
            ),
            Self::ReferenceConflict => (
                "reference_conflict",
                "Referenced target changed",
                StatusCode::CONFLICT,
            ),
            Self::RelationPrebindingFanoutExceeded => (
                "relation_prebinding_fanout_exceeded",
                "Relation prebinding fanout exceeded",
                StatusCode::CONFLICT,
            ),
            Self::StableNodeIdChanged => (
                "stable_node_id_changed",
                "Stable node identity changed",
                StatusCode::CONFLICT,
            ),
            Self::FormReferenceConflict => (
                "form_reference_conflict",
                "Form reference conflict",
                StatusCode::CONFLICT,
            ),
            Self::InboundReferenceConflict => (
                "inbound_reference_conflict",
                "Inbound reference conflict",
                StatusCode::CONFLICT,
            ),
            Self::DetectionMismatch => (
                "detection_mismatch",
                "Detection does not match",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::DetectionExpired => ("detection_expired", "Detection expired", StatusCode::GONE),
            Self::DuplicateWord => (
                "duplicate_word",
                "Word already exists",
                StatusCode::CONFLICT,
            ),
            Self::SurfaceMatchAcknowledgementRequired => (
                "surface_match_acknowledgement_required",
                "Surface match acknowledgement required",
                StatusCode::CONFLICT,
            ),
            Self::SurfaceMatchesChanged => (
                "surface_matches_changed",
                "Surface matches changed",
                StatusCode::CONFLICT,
            ),
            Self::SurfaceMatchSnapshotExpired => (
                "surface_match_snapshot_expired",
                "Surface match snapshot expired",
                StatusCode::GONE,
            ),
            Self::SurfacePolicyChanged => (
                "surface_policy_changed",
                "Surface policy changed",
                StatusCode::CONFLICT,
            ),
            Self::ExactHeadwordCreationTemporarilyDisabled => (
                "exact_headword_creation_temporarily_disabled",
                "Exact headword creation temporarily disabled",
                StatusCode::CONFLICT,
            ),
            Self::MultipleActiveExactHeadwordPublicationsNotEnabled => (
                "multiple_active_exact_headword_publications_not_enabled",
                "Multiple active exact headword publications not enabled",
                StatusCode::CONFLICT,
            ),
            Self::IdempotencyConflict => (
                "idempotency_conflict",
                "Idempotency key conflict",
                StatusCode::CONFLICT,
            ),
            Self::StepNotReachable => (
                "step_not_reachable",
                "Step not reachable",
                StatusCode::CONFLICT,
            ),
            Self::ValidationFailed => (
                "validation_failed",
                "Validation failed",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::SmartLexiconV3StorageUnavailable => (
                "smart_lexicon_v3_storage_unavailable",
                "Smart Lexicon V3 storage unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::SmartLexiconV3DetectionUnavailable => (
                "smart_lexicon_v3_detection_unavailable",
                "Smart Lexicon V3 surface detection unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::DownstreamConfirmationRequired => (
                "downstream_confirmation_required",
                "Downstream confirmation required",
                StatusCode::CONFLICT,
            ),
            Self::EntryArchived => ("entry_archived", "Entry archived", StatusCode::CONFLICT),
            Self::EntryNotDeletable => (
                "entry_not_deletable",
                "Entry cannot be deleted",
                StatusCode::CONFLICT,
            ),
            Self::EntryDeleteForbidden => (
                "entry_delete_forbidden",
                "Entry can only be deleted by its creator",
                StatusCode::FORBIDDEN,
            ),
            Self::EntryEditForbidden => (
                "entry_edit_forbidden",
                "Unpublished drafts can only be edited by their creator",
                StatusCode::FORBIDDEN,
            ),
            Self::EntryAnnotationForbidden => (
                "entry_annotation_forbidden",
                "Entry annotation can only be edited by its creator",
                StatusCode::FORBIDDEN,
            ),
            Self::EntryHasInboundPreboundRelations => (
                "entry_has_inbound_prebound_relations",
                "Entry has inbound prebound relations",
                StatusCode::CONFLICT,
            ),
            Self::EntryHasInboundPublicationRefs => (
                "entry_has_inbound_publication_refs",
                "Entry has inbound publication references",
                StatusCode::CONFLICT,
            ),
            Self::EntryHasUnavailablePublicationRefs => (
                "entry_has_unavailable_publication_refs",
                "Entry has unavailable publication references",
                StatusCode::CONFLICT,
            ),
            Self::WordNotFound => ("word_not_found", "Word not found", StatusCode::NOT_FOUND),
            Self::SentenceNotFound => (
                "sentence_not_found",
                "Sentence not found",
                StatusCode::NOT_FOUND,
            ),
            Self::SentenceAssociationsUnresolved => (
                "sentence_associations_unresolved",
                "Sentence associations are not resolved for the current text",
                StatusCode::CONFLICT,
            ),
            Self::FormContentsClientUpgradeRequired => (
                "form_contents_client_upgrade_required",
                "Shared form content requires an updated client",
                StatusCode::CONFLICT,
            ),
            Self::SentenceAssociationClientUpgradeRequired => (
                "sentence_association_client_upgrade_required",
                "Sentence association client upgrade required",
                StatusCode::CONFLICT,
            ),
            Self::PendingSentenceAssociationNotFound => (
                "pending_sentence_association_not_found",
                "Pending sentence association not found",
                StatusCode::NOT_FOUND,
            ),
            Self::PendingSentenceAssociationClaimed => (
                "pending_sentence_association_claimed",
                "Pending sentence association already claimed",
                StatusCode::CONFLICT,
            ),
            Self::PublicationNotFound => (
                "publication_not_found",
                "Publication not found",
                StatusCode::NOT_FOUND,
            ),
            Self::PartOfSpeechInUse => (
                "part_of_speech_in_use",
                "Part of speech in use",
                StatusCode::CONFLICT,
            ),
            Self::SubPartOfSpeechInUse => (
                "sub_part_of_speech_in_use",
                "Sub part of speech in use",
                StatusCode::CONFLICT,
            ),
            Self::SubPartOfSpeechNotAllowed => (
                "sub_part_of_speech_not_allowed",
                "Sub part of speech not allowed",
                StatusCode::CONFLICT,
            ),
            Self::PartOfSpeechHasSubParts => (
                "part_of_speech_has_sub_parts",
                "Part of speech still has sub parts",
                StatusCode::CONFLICT,
            ),
            Self::PartOfSpeechHasFormTypes => (
                "part_of_speech_has_form_types",
                "Part of speech still has form types",
                StatusCode::CONFLICT,
            ),
            Self::InvalidSpeechPreview => (
                "invalid_speech_preview",
                "Invalid speech preview",
                StatusCode::BAD_REQUEST,
            ),
            Self::SpeechVoiceNotFound => (
                "speech_voice_not_found",
                "Speech voice not found",
                StatusCode::NOT_FOUND,
            ),
            Self::SpeechPreviewInProgress => (
                "speech_preview_in_progress",
                "Speech preview is being generated",
                StatusCode::CONFLICT,
            ),
            Self::SpeechProviderUnavailable => (
                "speech_provider_unavailable",
                "Speech provider unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::LexiconAssistantRateLimited => (
                "lexicon_assistant_rate_limited",
                "Lexicon assistant rate limited",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::SpeechRateLimited => (
                "speech_rate_limited",
                "Speech provider rate limited",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::SpeechStorageUnavailable => (
                "speech_storage_unavailable",
                "Speech storage unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::UnsupportedAudioContentType => (
                "unsupported_audio_content_type",
                "Unsupported audio content type",
                StatusCode::BAD_REQUEST,
            ),
            Self::AudioFileTooLarge => (
                "audio_file_too_large",
                "Audio file too large",
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            Self::AudioUploadNotCompleted => (
                "audio_upload_not_completed",
                "Audio upload not completed",
                StatusCode::BAD_REQUEST,
            ),
            Self::InvalidAudioKey => (
                "invalid_audio_key",
                "Invalid audio upload key",
                StatusCode::BAD_REQUEST,
            ),
            Self::AudioStorageNotConfigured => (
                "audio_storage_not_configured",
                "Audio storage is not configured",
                StatusCode::NOT_IMPLEMENTED,
            ),
            Self::AudioAssetNotFound => (
                "audio_asset_not_found",
                "Audio asset not found",
                StatusCode::NOT_FOUND,
            ),
            Self::HandwritingRateLimited => (
                "handwriting_rate_limited",
                "Too many handwriting requests",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::ServiceUnavailable => (
                "service_unavailable",
                "Service unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            Self::InternalError => (
                "internal_error",
                "Internal server error",
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        };
        ErrorDescriptor {
            slug,
            title,
            default_status,
        }
    }

    pub fn type_uri(self) -> String {
        format!("urn:tsz:problem:{}", self.descriptor().slug)
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProblemDetails {
    /// RFC 9457 问题类型；同一 code 永久映射到同一 URI。
    #[serde(rename = "type")]
    #[schema(rename = "type", example = "urn:tsz:problem:invalid_phone")]
    pub type_uri: String,
    /// 类型级稳定短标题；客户端不得据此分支。
    pub title: &'static str,
    /// 与 HTTP 状态行一致。
    pub status: u16,
    /// 本次错误的安全说明；客户端不得据此分支。
    pub detail: String,
    #[schema(example = "invalid_phone")]
    pub code: ErrorCode,
    /// 表单错误对应的请求字段；非字段错误省略。
    #[schema(example = "phone")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<&'static str>,
    /// 多字段/多节点校验问题；智能词库等复杂表单按稳定 node_id 定位。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub field_issues: Option<Vec<crate::lexicon::dto::V3DraftValidationIssue>>,
    /// 领域错误的结构化上下文；客户端不得解析 detail 文案。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub meta: Option<ProblemMeta>,
}

#[derive(Debug, Default, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProblemMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub annotation_conflict: Option<crate::lexicon::dto::EntryAnnotationConflict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub current_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub current_lifecycle_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub usage_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub part_of_speech_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub word_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub max_reachable_step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub affected_node_ids: Option<Vec<uuid::Uuid>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reference_locations: Option<Vec<ProblemReferenceLocation>>,
    /// `inbound_reference_conflict`：本次写入会破坏或已失效的入站引用，最多 500 条。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, max_items = 500)]
    pub inbound_references: Option<Vec<crate::lexicon::dto::InboundReferenceV3>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub surface_match_page: Option<crate::lexicon::dto::SurfaceMatchPageV3>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub current_policy_name: Option<crate::lexicon::dto::SurfacePolicyNameV2>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub current_policy_epoch: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProblemReferenceLocation {
    pub target_sense_id: uuid::Uuid,
    pub source_entry_id: uuid::Uuid,
    pub source_publication_id: uuid::Uuid,
    pub source_node_id: uuid::Uuid,
    pub reference_kind: String,
}

#[derive(Debug)]
struct ErrorResponse {
    problem: ProblemDetails,
    detail: Option<crate::i18n::errors::DetailTemplate>,
    issue_detail: Option<crate::i18n::errors::IssueTemplate>,
}

#[derive(Debug)]
pub struct AppError {
    status: StatusCode,
    /// 装箱：`ProblemDetails` 有 472 字节（其中 `ProblemMeta` 独占 360），内联会让每个
    /// `Result<_, AppError>` 的 Err 分支背上 488 字节，clippy 的 `result_large_err` 会在
    /// 全仓库 62 处报错。装箱后 `AppError` 降到 24 字节，且 `ProblemDetails` 之后再长也
    /// 不会重新触发——只装箱 `meta` 只能降到 136，离阈值 128 太近，加一个字段就又炸。
    /// 错误是异常路径，一次堆分配的代价可以忽略。
    response: Box<ErrorResponse>,
    source: Option<anyhow::Error>,
    retry_after: Option<u64>,
}

// 本次改动的全部价值在于 AppError 保持小体积。解箱 response、或往 AppError 里直接塞大字段，
// 反馈会是 62 个分散在各 handler 的 clippy result_large_err，很难一眼看出根因在这里。
// 编译期直接钉死，失败时就指着这一行。128 是 clippy result_large_err 的默认阈值。
const _: () = assert!(
    size_of::<AppError>() <= 128,
    "AppError 超过了 clippy result_large_err 的默认阈值 128 字节：别解箱 response，也别往 AppError 里直接加大字段"
);

impl AppError {
    fn new(
        status: StatusCode,
        code: ErrorCode,
        message: impl Into<String>,
        field: Option<&'static str>,
    ) -> Self {
        let descriptor = code.descriptor();
        Self {
            status,
            response: Box::new(ErrorResponse {
                problem: ProblemDetails {
                    type_uri: code.type_uri(),
                    title: descriptor.title,
                    status: status.as_u16(),
                    detail: message.into(),
                    code,
                    field,
                    field_issues: None,
                    meta: None,
                },
                detail: None,
                issue_detail: None,
            }),
            source: None,
            retry_after: None,
        }
    }

    pub(crate) fn request_error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(code.descriptor().default_status, code, message, None)
    }

    pub fn bad_request(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message, None)
    }

    pub fn validation(code: ErrorCode, field: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message, Some(field))
    }

    pub fn unprocessable(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, message, None)
    }

    pub fn unauthorized(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, message, None)
    }

    pub fn forbidden(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, message, None)
    }

    pub fn conflict(
        code: ErrorCode,
        field: Option<&'static str>,
        message: impl Into<String>,
    ) -> Self {
        Self::new(StatusCode::CONFLICT, code, message, field)
    }

    pub fn gone(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, code, message, None)
    }

    pub fn locked(message: impl Into<String>) -> Self {
        Self::new(StatusCode::LOCKED, ErrorCode::AccountLocked, message, None)
    }

    pub fn rate_limited(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, code, message, None)
    }

    pub fn with_retry_after(mut self, seconds: u64) -> Self {
        self.retry_after = Some(seconds.max(1));
        self
    }

    pub(crate) fn with_detail_template(
        mut self,
        detail: crate::i18n::errors::DetailTemplate,
    ) -> Self {
        self.response.detail = Some(detail);
        self
    }

    pub(crate) fn with_issue_template(
        mut self,
        detail: Option<crate::i18n::errors::IssueTemplate>,
    ) -> Self {
        self.response.issue_detail = detail;
        self
    }

    pub fn unavailable(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, code, message, None)
    }

    pub fn unavailable_with_source<E: Into<anyhow::Error>>(
        code: ErrorCode,
        message: impl Into<String>,
        source: E,
    ) -> Self {
        let mut error = Self::unavailable(code, message);
        error.source = Some(source.into());
        error
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, message, None)
    }

    pub fn not_found_with_code(code: ErrorCode, message: impl Into<String>) -> Self {
        debug_assert_eq!(code.descriptor().default_status, StatusCode::NOT_FOUND);
        Self::new(StatusCode::NOT_FOUND, code, message, None)
    }

    pub fn with_word_id(mut self, id: uuid::Uuid) -> Self {
        self.response
            .problem
            .meta
            .get_or_insert_with(ProblemMeta::default)
            .word_id = Some(id);
        self
    }

    pub fn with_sentence_id(mut self, id: uuid::Uuid) -> Self {
        self.response
            .problem
            .meta
            .get_or_insert_with(ProblemMeta::default)
            .sentence_id = Some(id);
        self
    }

    pub fn with_meta(mut self, meta: ProblemMeta) -> Self {
        self.response.problem.meta = Some(meta);
        self
    }

    pub(crate) fn first_field_issue(&self) -> Option<&crate::lexicon::dto::V3DraftValidationIssue> {
        self.response.problem.field_issues.as_deref()?.first()
    }

    pub fn with_v3_field_issues(
        mut self,
        issues: Vec<crate::lexicon::dto::V3DraftValidationIssue>,
    ) -> Self {
        self.response.problem.field_issues = Some(issues);
        self
    }

    /// 内部原因仅写服务端日志，对外固定为 internal_error。
    pub fn internal<E: Into<anyhow::Error>>(source: E) -> Self {
        let source = source.into();
        if source
            .downcast_ref::<sqlx::Error>()
            .and_then(|e| e.as_database_error())
            .and_then(|e| e.constraint())
            == Some("pre_a1_control")
        {
            return Self::conflict(
                ErrorCode::PreA1Unavailable,
                Some("level"),
                "Pre-A1 is not available",
            );
        }
        let timeout = matches!(
            crate::safe_log::error_kind(source.as_ref()),
            "database_pool_timeout" | "database_statement_timeout" | "database_lock_timeout"
        );
        let mut error = if timeout {
            Self::unavailable(
                ErrorCode::ServiceUnavailable,
                "database temporarily unavailable; outcome may be unknown",
            )
        } else {
            Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::InternalError,
                "internal error",
                None,
            )
        };
        error.source = Some(source);
        error
    }

    pub fn status_code(&self) -> StatusCode {
        self.status
    }

    pub fn code(&self) -> ErrorCode {
        self.response.problem.code
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.response.problem.detail)
    }
}

impl Error for AppError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_ref().map(|source| source.as_ref())
    }
}

impl IntoResponse for AppError {
    fn into_response(mut self) -> Response {
        let locale = crate::i18n::output::current_locale();
        if let Some(locale) = locale {
            crate::i18n::errors::localize(&mut self.response.problem, locale);
            if let Some(detail) = &self.response.detail {
                self.response.problem.detail = detail.render(locale);
            }
            if let (Some(template), Some(issues)) = (
                &self.response.issue_detail,
                &mut self.response.problem.field_issues,
            ) && let Some(issue) = issues.first_mut()
                && let Some(message) = template.render(locale)
            {
                issue.message = message;
            }
        }
        if let Some(source) = &self.source {
            tracing::error!(
                error_kind = crate::safe_log::error_kind(source.as_ref()),
                status = %self.status,
                code = ?self.response.problem.code,
                "request failed"
            );
        }
        let mut response = (self.status, Json(self.response.problem)).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/problem+json"),
        );
        if let Some(locale) = locale {
            crate::i18n::output::localized_headers(locale, response.headers_mut());
        }
        if let Some(seconds) = self.retry_after {
            response.headers_mut().insert(
                header::RETRY_AFTER,
                header::HeaderValue::from_str(&seconds.to_string())
                    .expect("integer Retry-After is a valid header"),
            );
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header;
    use http_body_util::BodyExt;
    use serde_json::json;
    use std::collections::HashSet;

    async fn response_json(error: AppError) -> (StatusCode, serde_json::Value) {
        let response = error.into_response();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn validation_error_has_stable_code_and_field() {
        let (status, body) = response_json(AppError::validation(
            ErrorCode::InvalidPhone,
            "phone",
            "invalid phone",
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({
                "type":"urn:tsz:problem:invalid_phone",
                "title":"Invalid phone",
                "status":400,
                "detail":"invalid phone",
                "code":"invalid_phone",
                "field":"phone"
            })
        );
    }

    #[tokio::test]
    async fn v3_identity_conflicts_have_distinct_stable_409_problem_codes() {
        for (code, slug) in [
            (ErrorCode::StableNodeIdChanged, "stable_node_id_changed"),
            (ErrorCode::FormReferenceConflict, "form_reference_conflict"),
            (
                ErrorCode::InboundReferenceConflict,
                "inbound_reference_conflict",
            ),
        ] {
            let (status, body) =
                response_json(AppError::conflict(code, None, "V3 contract conflict")).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["status"], 409);
            assert_eq!(body["code"], slug);
            assert_eq!(body["type"], format!("urn:tsz:problem:{slug}"));
        }
    }

    #[tokio::test]
    async fn non_field_error_omits_field() {
        let (_, body) = response_json(AppError::unauthorized(
            ErrorCode::InvalidCredentials,
            "invalid credentials",
        ))
        .await;
        assert_eq!(
            body,
            json!({
                "type":"urn:tsz:problem:invalid_credentials",
                "title":"Invalid credentials",
                "status":401,
                "detail":"invalid credentials",
                "code":"invalid_credentials"
            })
        );
    }

    #[tokio::test]
    async fn internal_error_hides_source() {
        let (status, body) =
            response_json(AppError::internal(anyhow::anyhow!("database password"))).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            body,
            json!({
                "type":"urn:tsz:problem:internal_error",
                "title":"Internal server error",
                "status":500,
                "detail":"internal error",
                "code":"internal_error"
            })
        );
        assert!(!body.to_string().contains("database password"));
    }

    #[test]
    fn display_never_exposes_internal_source() {
        let error = AppError::internal(anyhow::anyhow!("secret"));
        assert_eq!(error.to_string(), "internal error");
    }

    #[test]
    fn descriptors_are_complete_unique_and_consistent() {
        let mut slugs = HashSet::new();
        let mut type_uris = HashSet::new();

        for code in ErrorCode::ALL {
            let descriptor = code.descriptor();
            let serialized = serde_json::to_value(code).unwrap();
            assert_eq!(serialized, descriptor.slug);
            assert!(!descriptor.title.trim().is_empty());
            assert!(
                slugs.insert(descriptor.slug),
                "duplicate slug: {}",
                descriptor.slug
            );
            assert!(
                type_uris.insert(code.type_uri()),
                "duplicate type URI for {code:?}"
            );
            assert!((400..600).contains(&descriptor.default_status.as_u16()));
        }
    }

    #[tokio::test]
    async fn every_descriptor_default_status_matches_http_and_body_status() {
        for code in ErrorCode::ALL {
            let expected = code.descriptor().default_status;
            let (status, body) = response_json(AppError::request_error(code, "safe detail")).await;
            assert_eq!(status, expected, "default HTTP status for {code:?}");
            assert_eq!(
                body["status"],
                expected.as_u16(),
                "body status for {code:?}"
            );
            assert_eq!(body["type"], code.type_uri(), "type URI for {code:?}");
        }
    }

    #[tokio::test]
    async fn status_body_and_problem_content_type_are_consistent() {
        let response =
            AppError::unprocessable(ErrorCode::InvalidRequestBody, "invalid request body")
                .into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/problem+json"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], 422);
        assert_eq!(body["code"], "invalid_request_body");
        assert!(body.get("error").is_none());
    }
}
