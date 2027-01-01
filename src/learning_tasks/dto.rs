use crate::api::PaginationMeta;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum LearningRewardStatus {
    InProgress,
    ThresholdNotMet,
    Awarded,
    RewardDisabled,
    WalletUnavailable,
}
#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct LearningRewardQuery {
    pub business_day: Option<NaiveDate>,
}
#[derive(Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct LearningRewardDay {
    pub business_day: NaiveDate,
    pub server_time: DateTime<Utc>,
    #[schema(required = true)]
    pub rule_version: Option<String>,
    #[schema(required = true)]
    pub minimum_units: Option<i32>,
    #[schema(required = true, pattern = "^[1-9][0-9]{0,18}$")]
    pub daily_amount: Option<String>,
    #[schema(minimum = 0, maximum = 200)]
    pub qualifying_units: i32,
    pub status: LearningRewardStatus,
    #[schema(pattern = "^(0|[1-9][0-9]{0,18})$")]
    pub awarded_amount: String,
    #[schema(required = true)]
    pub operation_id: Option<Uuid>,
    #[schema(required = true)]
    pub settled_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum LearningTaskType {
    Daily,
    Longterm,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum LearningTaskState {
    Active,
    Archived,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum LearningRunState {
    Active,
    Completed,
    Expired,
    Invalidated,
    Cancelled,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningContext {
    pub cefr_level: String,
    pub english_variant: String,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewLearningTask {
    pub task_type: LearningTaskType,
    pub wordlist_ids: Vec<Uuid>,
    #[schema(required = true)]
    pub daily_question_count: Option<i32>,
    #[schema(required = true)]
    pub ends_at: Option<DateTime<Utc>>,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateLearningTask {
    pub idempotency_key: Uuid,
    pub name: String,
    pub task_type: LearningTaskType,
    pub wordlist_ids: Vec<Uuid>,
    #[schema(required = true)]
    pub daily_question_count: Option<i32>,
    #[schema(required = true)]
    pub ends_at: Option<DateTime<Utc>>,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameLearningTask {
    pub expected_revision: i64,
    pub name: String,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchiveLearningTask {
    pub expected_revision: i64,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartLearningRun {
    pub idempotency_key: Uuid,
    pub expected_revision: i64,
    #[schema(required = true)]
    pub after_run_id: Option<Uuid>,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum SubmitLearningAnswer {
    // Keep this field order: text and follow-along receipts hash the serialized request.
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follow_along_attempt_id: Option<Uuid>,
        idempotency_key: Uuid,
        question_id: Uuid,
        answer: String,
    },
    Selection {
        idempotency_key: Uuid,
        question_id: Uuid,
        #[schema(min_items = 1, max_items = 6)]
        selected_option_ids: Vec<String>,
    },
}
impl SubmitLearningAnswer {
    pub(crate) fn canonicalize(&mut self) -> Result<(Uuid, Uuid), crate::error::AppError> {
        match self {
            Self::Text {
                idempotency_key,
                question_id,
                ..
            } => Ok((*idempotency_key, *question_id)),
            Self::Selection {
                idempotency_key,
                question_id,
                selected_option_ids,
            } => {
                if !(1..=6).contains(&selected_option_ids.len()) {
                    return Err(super::repository::invalid("请选择本题的有效选项"));
                }
                selected_option_ids.sort_unstable();
                if selected_option_ids
                    .windows(2)
                    .any(|pair| pair[0] == pair[1])
                {
                    return Err(super::repository::invalid("同一选项不能重复提交"));
                }
                Ok((*idempotency_key, *question_id))
            }
        }
    }
}
#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub struct LearningPageQuery {
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub state: Option<LearningTaskState>,
}
#[derive(Debug, Clone, Default, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningExclusions {
    pub unavailable_entries: i64,
    pub context_dependent: i64,
    pub no_chinese_definition: i64,
    pub no_base_form: i64,
    pub answer_in_prompt: i64,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPreview {
    pub eligible_count: i64,
    pub entry_count: i64,
    pub exclusions: LearningExclusions,
    pub settings: LearningContext,
    pub can_start: bool,
}
#[derive(Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct LearningTask {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_type: Option<String>,
    pub id: Uuid,
    pub name: String,
    pub task_type: LearningTaskType,
    pub wordlist_ids: Vec<Uuid>,
    #[schema(required = true)]
    pub daily_question_count: Option<i32>,
    #[schema(required = true)]
    pub ends_at: Option<DateTime<Utc>>,
    pub state: LearningTaskState,
    pub revision: i64,
    pub created_at: DateTime<Utc>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningTaskDetail {
    pub task: LearningTask,
    pub server_time: DateTime<Utc>,
    pub business_day: NaiveDate,
    pub timezone: String,
    #[schema(required = true)]
    pub current_run: Option<LearningRun>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningTaskPage {
    pub items: Vec<LearningTaskDetail>,
    pub pagination: PaginationMeta,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPhaseSummary {
    pub total_count: i32,
    pub answered_count: i32,
    pub correct_count: i32,
    pub skipped_count: i32,
    pub accuracy: f64,
    #[schema(required = true)]
    pub reason: Option<String>,
}
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningPhaseKind {
    FollowAlong,
    SingleChoice,
    Dictation,
    MultiSelect,
    Translation,
}
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningPhaseState {
    Pending,
    Active,
    AwaitingSummary,
    Completed,
    Skipped,
}
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningRunPhaseState {
    Active,
    AwaitingSummary,
    Completed,
}
impl LearningRunPhaseState {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "awaiting_summary" => Some(Self::AwaitingSummary),
            "completed" => Some(Self::Completed),
            _ => None,
        }
    }
}
impl LearningPhaseKind {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "follow_along" => Some(Self::FollowAlong),
            "single_choice" => Some(Self::SingleChoice),
            "dictation" => Some(Self::Dictation),
            "multi_select" => Some(Self::MultiSelect),
            "translation" => Some(Self::Translation),
            _ => None,
        }
    }
}
impl LearningPhaseState {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "active" => Some(Self::Active),
            "awaiting_summary" => Some(Self::AwaitingSummary),
            "completed" => Some(Self::Completed),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPhase {
    pub id: Uuid,
    pub phase_index: i16,
    pub kind: LearningPhaseKind,
    pub state: LearningPhaseState,
    pub question_count: i32,
    pub answered_count: i32,
    pub correct_count: i32,
    pub skipped_count: i32,
    #[schema(required = true)]
    pub summary: Option<LearningPhaseSummary>,
    #[schema(required = true)]
    pub started_at: Option<DateTime<Utc>>,
    #[schema(required = true)]
    pub completed_at: Option<DateTime<Utc>>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningRun {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skill_progress: Option<crate::learning_tasks::skills::SkillProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub adaptive: Option<super::adaptive::AdaptiveProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation_summary: Option<super::translation::LearningTranslationSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub practice_mode: Option<String>,
    #[schema(required = true)]
    pub phase_state: Option<LearningRunPhaseState>,
    #[schema(required = true)]
    pub active_phase_index: Option<i16>,
    pub phases: Vec<LearningPhase>,
    pub id: Uuid,
    pub task_id: Uuid,
    pub task_type: LearningTaskType,
    pub state: LearningRunState,
    pub question_type: String,
    pub task_revision: i64,
    #[schema(required = true)]
    pub business_day: Option<NaiveDate>,
    #[schema(required = true)]
    pub expires_at: Option<DateTime<Utc>>,
    pub started_at: DateTime<Utc>,
    pub server_time: DateTime<Utc>,
    pub settings: LearningContext,
    pub target_count: i32,
    pub answered_count: i64,
    pub correct_count: i64,
    pub generation_version: String,
    pub grading_version: String,
    #[schema(required = true)]
    pub completion_id: Option<Uuid>,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPrompt {
    pub definition: String,
    pub part_of_speech: String,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningFollowAlongOutcome {
    Confirmed,
    Uncertain,
    Skipped,
}

impl LearningFollowAlongOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Uncertain => "uncertain",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningAnswerFeedback {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub full_structure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub follow_along_outcome: Option<LearningFollowAlongOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub correct_option_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub selected_option_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub correct_option_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub explanation: Option<String>,
    pub answer_id: Uuid,
    pub submitted_answer: String,
    pub is_correct: bool,
    pub accepted_at: DateTime<Utc>,
    pub accepted_answers: Vec<String>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningFollowAlongQuestion {
    pub id: Uuid,
    #[schema(minimum = 1)]
    pub position: i32,
    pub word: String,
    #[schema(required = true)]
    pub part_of_speech: Option<String>,
    #[schema(required = true)]
    pub ipa: Option<String>,
    pub locale: crate::follow_along::dto::FollowAlongLocale,
    pub meanings: Vec<crate::follow_along::dto::FollowAlongMeaning>,
    pub content_available: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningQuestion {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub group_index: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub group_size: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skill_kind: Option<super::skills::SkillKind>,

    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub feedback_pending: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub adaptive_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation: Option<super::translation::LearningTranslationQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub follow_along: Option<LearningFollowAlongQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub multi_select: Option<LearningMultiSelect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub form_spelling: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub practice_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub options: Option<Vec<LearningOption>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub meaning_choice: Option<LearningMeaningChoice>,
    pub id: Uuid,
    pub position: i32,
    pub answered: bool,
    pub content_available: bool,
    #[schema(required = true)]
    pub prompt: Option<LearningPrompt>,
    #[schema(required = true)]
    pub feedback: Option<LearningAnswerFeedback>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningQuestionPage {
    pub items: Vec<LearningQuestion>,
    pub pagination: PaginationMeta,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningQuestionPageResponse {
    pub items: Vec<LearningQuestion>,
    pub pagination: PaginationMeta,
    /// 与题目同一事务内读取的练习进度，仅 run-page-v1 客户端接收。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub current_run: Option<LearningRun>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningRunPage {
    pub items: Vec<LearningRun>,
    pub pagination: PaginationMeta,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningAnswerReceipt {
    pub answer_id: Uuid,
    pub question_id: Uuid,
    pub is_correct: bool,
    pub accepted_at: DateTime<Utc>,
    pub phase_completed: bool,
    #[schema(required = true)]
    pub phase_summary: Option<LearningPhaseSummary>,
    #[schema(required = true)]
    pub next_phase: Option<LearningPhase>,
    pub run: LearningRun,
    pub question: LearningQuestion,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningOption {
    pub option_id: String,
    pub spelling: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningUsage {
    /// True when the full published example disambiguates the target sense.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub is_sentence: Option<bool>,
    pub text: String,
    pub highlight_start: usize,
    pub highlight_end: usize,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningMeaningChoice {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub custom: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub usage: Option<LearningUsage>,
    pub spelling: String,
    pub options: Vec<LearningMeaningOption>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningMeaningOption {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pos_label: Option<String>,
    pub option_id: String,
    pub definition: String,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningChoiceExplanation {
    pub question_id: Uuid,
    #[schema(min_items = 4, max_items = 4)]
    pub options: Vec<LearningChoicePair>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub example: Option<LearningChoiceExample>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningChoicePair {
    pub option_id: String,
    pub spelling: String,
    pub definition: String,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningChoiceExample {
    pub text: String,
    pub translation: String,
    /// Half-open Unicode scalar range in `text`.
    pub highlight_start: usize,
    pub highlight_end: usize,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningMultiSelect {
    pub text: String,
    /// True for questions covering the meanings selected by the wordlist author.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_scoped: Option<bool>,
    /// Half-open range measured in Unicode code points.
    pub highlight_start: usize,
    pub highlight_end: usize,
    pub options: Vec<LearningMeaningOption>,
}

#[cfg(test)]
mod answer_contract_tests {
    use super::*;
    use serde_json::{Value, json};

    fn payload() -> Value {
        json!({"idempotency_key": Uuid::nil(), "question_id": Uuid::nil()})
    }

    #[test]
    fn replay_key_is_order_independent_only_for_sets() {
        let hash = |options: &[&str]| {
            let mut value = payload();
            value["selected_option_ids"] = json!(options);
            let mut input: SubmitLearningAnswer = serde_json::from_value(value).unwrap();
            input.canonicalize()?;
            crate::platform::hash_json(&input)
        };
        assert_eq!(hash(&["a", "b"]).unwrap(), hash(&["b", "a"]).unwrap());
        assert_ne!(hash(&["a", "b"]).unwrap(), hash(&["a"]).unwrap());
        assert!(hash(&["a", "a"]).is_err());
        assert!(hash(&[]).is_err());
        let wire = format!(
            r#"{{"idempotency_key":"{}","question_id":"{}","answer":" apple "}}"#,
            Uuid::nil(),
            Uuid::nil()
        );
        let mut input: SubmitLearningAnswer = serde_json::from_str(&wire).unwrap();
        input.canonicalize().unwrap();
        assert_eq!(serde_json::to_string(&input).unwrap(), wire);
    }

    #[test]
    fn follow_along_replay_retains_its_previous_request_encoding() {
        let wire = format!(
            r#"{{"follow_along_attempt_id":"{}","idempotency_key":"{}","question_id":"{}","answer":""}}"#,
            Uuid::from_u128(1),
            Uuid::nil(),
            Uuid::nil()
        );
        let mut assessed: SubmitLearningAnswer = serde_json::from_str(&wire).unwrap();
        assessed.canonicalize().unwrap();
        assert_eq!(serde_json::to_string(&assessed).unwrap(), wire);

        let mut skip = payload();
        skip["answer"] = json!("");
        let omitted: SubmitLearningAnswer = serde_json::from_value(skip.clone()).unwrap();
        skip["follow_along_attempt_id"] = Value::Null;
        let explicit_null: SubmitLearningAnswer = serde_json::from_value(skip).unwrap();
        assert_eq!(
            crate::platform::hash_json(&omitted).unwrap(),
            crate::platform::hash_json(&explicit_null).unwrap(),
        );
    }

    #[test]
    fn structured_selection_accepts_only_one_answer_representation() {
        let mut selection = payload();
        selection["selected_option_ids"] = json!(["b", "a"]);
        assert!(serde_json::from_value::<SubmitLearningAnswer>(selection.clone()).is_ok());
        selection["answer"] = json!("a");
        assert!(serde_json::from_value::<SubmitLearningAnswer>(selection).is_err());
        assert!(serde_json::from_value::<SubmitLearningAnswer>(payload()).is_err());
    }
}
