use super::{
    assistant_contract::EntryAssistantLocale, model::NextDraft, sentence_model::NextSentence,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublicationBase {
    /// Read a check already requested for this revision without starting or retrying synthesis.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub poll_only: bool,
    #[schema(minimum = 1)]
    pub base_revision: i64,
    #[schema(minimum = 1)]
    pub base_lifecycle_revision: i64,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublishInput {
    pub request_id: Uuid,
    #[schema(minimum = 1)]
    pub base_revision: i64,
    #[schema(minimum = 1)]
    pub base_lifecycle_revision: i64,
    pub preview_token: String,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublicationIssue {
    pub node_id: Uuid,
    pub field: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub variant_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub target_locale: Option<EntryAssistantLocale>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub review_item_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, min_length = 1)]
    pub content_version: Option<String>,
}
impl NextPublicationIssue {
    pub(super) fn new(node_id: Uuid, field: &str, message: &str) -> Self {
        Self {
            node_id,
            field: field.into(),
            message: message.into(),
            sense_id: None,
            sentence_id: None,
            variant_id: None,
            target_locale: None,
            translation_id: None,
            review_item_id: None,
            content_version: None,
        }
    }
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublicationPreview {
    pub entry_id: Uuid,
    pub revision: i64,
    pub lifecycle_revision: i64,
    pub preview_token: String,
    pub issues: Vec<NextPublicationIssue>,
    pub warnings: Vec<NextPublicationIssue>,
    pub can_publish: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub follow_along_readiness: Option<Vec<NextFollowAlongReadiness>>,
    /// Negotiated, revision-scoped references. Audio delivery still checks the caller's access.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub prepared_form_audio: Option<Vec<NextPreparedFormAudio>>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPreparedFormAudio {
    /// Concrete reading ID, or variant ID for a shared spelling track.
    pub target_id: Uuid,
    pub locale: crate::follow_along::dto::FollowAlongLocale,
    pub asset_id: Uuid,
}
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextFollowAlongState {
    MissingSource,
    NotPrepared,
    Preparing,
    Ready,
    Unavailable,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFollowAlongReadiness {
    pub locale: crate::follow_along::dto::FollowAlongLocale,
    pub state: NextFollowAlongState,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub form_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pronunciation_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub message: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublicationSnapshot {
    pub draft: NextDraft,
    pub sentence_resources: Vec<NextSentence>,
    pub relation_targets: Vec<NextPublicationRelation>,
}
#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublicationRelation {
    pub entry_id: Uuid,
    pub sense_id: Uuid,
    pub publication_id: Uuid,
    pub headword: String,
    pub forms: Vec<super::model::NextForm>,
    pub gloss: String,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublication {
    pub id: Uuid,
    pub entry_id: Uuid,
    pub revision: i64,
    pub lifecycle_revision: i64,
    pub published_by_admin_id: Uuid,
    pub published_at: DateTime<Utc>,
    pub snapshot: NextPublicationSnapshot,
    /// Read-only text from the frozen snapshot for readers without sentence resource access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_texts: Option<NextPublishedSentenceTexts>,
}

/// Positions refer only to examples within this response. Shared examples appear once.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublishedSentenceTexts {
    pub by_sense: Vec<NextPublishedSenseExamples>,
    pub examples: Vec<Vec<NextPublishedSentenceVariant>>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublishedSenseExamples {
    pub sense_id: Uuid,
    pub example_indices: Vec<usize>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublishedSentenceVariant {
    pub locale: String,
    pub text: String,
    pub translations: Vec<NextPublishedTranslationText>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublishedTranslationText {
    pub locale: String,
    pub text: String,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPublicationState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialect_senses: Option<Vec<super::dialect_pairs::NextDialectSense>>,
    pub entry_id: Uuid,
    pub status: super::list_model::NextWorkspaceStatus,
    pub lifecycle_revision: i64,
    pub has_unpublished_changes: bool,
    #[schema(required)]
    pub current: Option<NextPublication>,
}
