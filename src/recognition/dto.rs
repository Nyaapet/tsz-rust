use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecognitionPeer {
    pub id: Uuid,
    pub entry_id: Uuid,
    pub word: String,
    pub british_word: String,
    pub definition: String,
    pub level: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct RecognitionExample {
    pub sentence_id: Uuid,
    pub variant_id: Uuid,
    pub locale: String,
    pub text: String,
    pub level: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct RecognitionSource {
    pub id: Uuid,
    pub entry_id: Uuid,
    pub publication_id: Uuid,
    pub meaning_id: Uuid,
    pub entry_level: String,
    pub level: String,
    pub pos: String,
    pub word: String,
    pub british_word: String,
    pub definitions: Vec<String>,
    pub english: Vec<String>,
    pub equivalents: Vec<String>,
    pub other_meanings: Vec<String>,
    pub examples: Vec<RecognitionExample>,
    pub context_only: bool,
    pub default_label: String,
    pub conflicts: Vec<String>,
    pub category: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, ToSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecognitionDraft {
    pub category: String,
    pub short_definition: String,
    pub us_sentence: String,
    pub gb_sentence: String,
    pub common_text: bool,
    #[serde(default)]
    pub standalone_gloss: bool,
    pub distractors: Vec<RecognitionPeer>,
}
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct RecognitionLevel {
    pub level: String,
    pub words: i64,
    pub meanings: i64,
    pub ready: i64,
    pub conflicts: i64,
}
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct RecognitionBatch {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub level: Option<String>,
    pub use_ai: bool,
    pub paused: bool,
    pub prepared: i64,
    pub pool_ready: bool,
    pub gap_only: bool,
    pub group_total: i64,
    pub group_ready: i64,
    pub group_failed: i64,
    pub total: i64,
    pub queued: i64,
    pub running: i64,
    pub review: i64,
    pub approved: i64,
    pub failed: i64,
    pub stale: i64,
}
#[derive(Serialize, ToSchema)]
pub struct RecognitionOverview {
    pub remaining: i64,
    pub levels: Vec<RecognitionLevel>,
    pub batches: Vec<RecognitionBatch>,
    pub categories: Vec<String>,
    pub ai_available: bool,
}
#[derive(Serialize, ToSchema)]
pub struct RecognitionItem {
    pub id: Uuid,
    pub batch_id: Uuid,
    pub source: RecognitionSource,
    pub status: String,
    pub revision: i64,
    pub draft: Option<RecognitionDraft>,
    pub issues: Vec<String>,
    pub note: String,
    pub stale: bool,
    pub requires_correction: bool,
    pub can_edit: bool,
    pub can_approve: bool,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct RecognitionFilter {
    pub batch_id: Option<Uuid>,
    pub entry_id: Option<Uuid>,
    pub status: Option<String>,
    pub level: Option<String>,
    pub q: Option<String>,
    pub page: Option<u32>,
}
#[derive(Serialize, ToSchema)]
pub struct RecognitionPage {
    pub total: i64,
    pub items: Vec<RecognitionItem>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct RecognitionSearch {
    pub source_id: Uuid,
    pub q: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct RecognitionIndex {
    pub indexed: i64,
    pub remaining: i64,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecognitionCreate {
    #[serde(default)]
    pub grammar_only: bool,
    #[serde(default)]
    pub gap_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(max_items = 1500)]
    pub entry_ids: Option<Vec<Uuid>>,
    pub request_id: Uuid,
    pub entry_id: Option<Uuid>,
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub levels: Option<Vec<String>>,
    #[schema(minimum = 1, maximum = 1500)]
    pub limit: i32,
    pub use_ai: bool,
}
#[derive(Deserialize, Serialize, ToSchema, Clone, Copy, Debug)]
#[serde(rename_all = "snake_case")]
pub enum RecognitionControl {
    Pause,
    Resume,
    Retry,
}
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecognitionChange {
    pub action: RecognitionControl,
}
#[derive(Deserialize, Serialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecognitionAction {
    Save,
    Approve,
    Reject,
    Withdraw,
}
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecognitionDecision {
    pub item_id: Uuid,
    pub revision: i64,
    pub draft: Option<RecognitionDraft>,
    #[serde(default)]
    pub usage_confirmed: bool,
    #[serde(default)]
    pub unique_confirmed: bool,
    #[serde(default)]
    pub locale_confirmed: bool,
    #[serde(default)]
    pub credible: Vec<u8>,
}
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecognitionReview {
    pub request_id: Uuid,
    pub action: RecognitionAction,
    pub note: Option<String>,
    #[serde(default)]
    pub auto_publish: bool,
    pub items: Vec<RecognitionDecision>,
}
#[derive(Serialize, Deserialize, ToSchema)]
pub struct RecognitionReceipt {
    pub updated: i32,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreePracticeOpen {
    pub level: Option<String>,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreePracticeAnswer {
    pub question_id: Uuid,
    pub option_id: Uuid,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreePracticeAdvance {
    pub question_id: Uuid,
}
#[derive(Serialize, Deserialize, ToSchema, Clone)]
pub struct FreePracticeOption {
    pub id: Uuid,
    pub text: String,
}
#[derive(Serialize, ToSchema)]
pub struct FreePracticeQuestion {
    pub id: Uuid,
    pub ipa: Option<String>,
    pub word: String,
    pub entry_id: Uuid,
    pub pos: String,
    pub sentence: String,
    pub options: Vec<FreePracticeOption>,
}
#[derive(Serialize, ToSchema)]
pub struct FreePracticeFeedback {
    pub chosen_id: Uuid,
    pub correct_id: Uuid,
    pub correct: bool,
}
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct FreePracticeList {
    pub level: String,
    pub total: i64,
    pub practiced: i64,
}
#[derive(Serialize, ToSchema)]
pub struct FreePractice {
    pub level: String,
    pub account_level: String,
    pub profile: String,
    pub total: i64,
    pub practiced: i64,
    pub lists: Vec<FreePracticeList>,
    pub question: Option<FreePracticeQuestion>,
    pub feedback: Option<FreePracticeFeedback>,
}
