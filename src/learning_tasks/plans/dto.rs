use super::super::dto::*;
use crate::api::PaginationMeta;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningSchedule {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
}
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FollowAlongMode {
    MixedV1,
    OnlyV1,
}
impl FollowAlongMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::MixedV1 => "mixed_v1",
            Self::OnlyV1 => "only_v1",
        }
    }
    pub(super) fn from_stored(value: &str) -> Self {
        match value {
            "mixed_v1" => Self::MixedV1,
            "only_v1" => Self::OnlyV1,
            _ => unreachable!("follow_along_mode check constraint"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranslationMode {
    MixedV1,
    OnlyV1,
}

impl TranslationMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::MixedV1 => "mixed_v1",
            Self::OnlyV1 => "only_v1",
        }
    }

    pub(super) fn from_stored(value: &str) -> Self {
        match value {
            "mixed_v1" => Self::MixedV1,
            "only_v1" => Self::OnlyV1,
            _ => unreachable!("translation_mode check constraint"),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(in crate::learning_tasks) struct ExtraQuestions {
    pub prepare_multiselect_review: bool,
    pub follow_along: Option<FollowAlongMode>,
    pub translation: Option<TranslationMode>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewLearningPlan {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skill_config: Option<crate::learning_tasks::skills::SkillConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub weak_from_run_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reuse_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub follow_along_mode: Option<FollowAlongMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation_mode: Option<TranslationMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub choice_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub practice_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_type: Option<String>,
    pub task_type: LearningTaskType,
    pub wordlist_ids: Vec<Uuid>,
    #[schema(required = true)]
    pub daily_question_count: Option<i32>,
    #[schema(required = true)]
    pub schedule: Option<LearningSchedule>,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateLearningPlan {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skill_config: Option<crate::learning_tasks::skills::SkillConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub weak_from_run_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub follow_along_mode: Option<FollowAlongMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation_mode: Option<TranslationMode>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reuse_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub choice_policy: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub accept_partial_choice: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub practice_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_type: Option<String>,
    pub idempotency_key: Uuid,
    pub name: String,
    pub task_type: LearningTaskType,
    pub wordlist_ids: Vec<Uuid>,
    #[schema(required = true)]
    pub daily_question_count: Option<i32>,
    #[schema(required = true)]
    pub schedule: Option<LearningSchedule>,
    pub preview_fingerprint: String,
}
impl CreateLearningPlan {
    pub fn preview(&self) -> PreviewLearningPlan {
        PreviewLearningPlan {
            skill_config: self.skill_config.clone(),
            weak_from_run_id: self.weak_from_run_id,
            reuse_active: self.reuse_active
                && self.practice_mode.as_deref() != Some(super::super::adaptive::MODE)
                && self.question_type.as_deref()
                    == Some(crate::question_bank::learning::FORM_SPELLING),
            follow_along_mode: self.follow_along_mode,
            translation_mode: self.translation_mode,
            choice_policy: self.choice_policy.clone(),
            practice_mode: self.practice_mode.clone(),
            question_type: self.question_type.clone(),
            task_type: self.task_type,
            wordlist_ids: self.wordlist_ids.clone(),
            daily_question_count: self.daily_question_count,
            schedule: self.schedule.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceUnavailableReason {
    TargetIneligible,
    MissingStructure,
    InsufficientCorrectOptions,
    OverlappingCorrectOptions,
    PreparingDistractors,
    EvidenceIncomplete,
    TargetUnaligned,
    InsufficientDistractors,
    CustomSourceUnsupported,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChoiceUnavailableItem {
    pub unit_key: String,
    pub source_wordlist_id: Uuid,
    #[schema(required = true)]
    pub entry_id: Option<Uuid>,
    #[schema(required = true)]
    pub item_id: Option<Uuid>,
    pub spelling: String,
    pub definition: String,
    pub reason: ChoiceUnavailableReason,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChoicePlanPreview {
    pub total_count: i64,
    pub unavailable_count: i64,
    pub unavailable_items: Vec<ChoiceUnavailableItem>,
    pub unavailable_truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PracticeQuestionType {
    SingleChoice,
    MultiSelect,
    Spelling,
    FollowAlong,
    Translation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PracticeReadinessReason {
    NoEligibleSource,
    MissingStructure,
    InsufficientCorrectOptions,
    OverlappingCorrectOptions,
    PreparingDistractors,
    EvidenceIncomplete,
    TargetUnaligned,
    InsufficientDistractors,
    MissingSpellingClue,
    MissingOfficialAudio,
    MissingTranslationExample,
    NotInFirstBatch,
}

#[derive(Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PracticeTypeReadiness {
    pub question_type: PracticeQuestionType,
    pub source_count: i64,
    pub first_batch_count: i64,
    pub reasons: Vec<PracticeReadinessReason>,
}

#[derive(Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviousPractice {
    pub run_id: Uuid,
    pub weak_count: i64,
}

#[derive(Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPlanPreview {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skill_preview: Option<crate::learning_tasks::skills::SkillPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub previous_practice: Option<PreviousPractice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub adaptive: Option<super::super::adaptive::AdaptiveProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub practice_readiness: Option<Vec<PracticeTypeReadiness>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub choice: Option<ChoicePlanPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation_count: Option<i64>,
    pub entry_count: i64,
    pub eligible_count: i64,
    pub custom_word_count: i64,
    pub exclusions: LearningExclusions,
    pub settings: LearningContext,
    #[schema(required = true)]
    pub estimated_learning_days: Option<i64>,
    #[schema(required = true)]
    pub available_learning_days: Option<i64>,
    pub can_create: bool,
    pub reasons: Vec<String>,
    pub preview_fingerprint: String,
    pub server_time: DateTime<Utc>,
    pub business_day: NaiveDate,
    pub timezone: String,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CycleOperation {
    Next,
    RestartBlocked,
    RefreshSources,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewLearningCycle {
    pub operation: CycleOperation,
    pub after_cycle_id: Uuid,
    pub expected_revision: i64,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateLearningCycle {
    #[serde(default, skip_serializing_if = "is_false")]
    pub accept_partial_choice: bool,
    pub operation: CycleOperation,
    pub after_cycle_id: Uuid,
    pub expected_revision: i64,
    pub preview_fingerprint: String,
    pub idempotency_key: Uuid,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningCyclePreview {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub source_refresh: Option<SourceRefreshPreview>,
    pub preview: LearningPlanPreview,
    pub earliest_day: NaiveDate,
    pub previous_covered_count: i64,
    pub previous_total_count: i32,
    pub previous_blocked_count: i64,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceRefreshPreview {
    pub refreshed_count: i64,
    pub changed_content_count: i64,
    pub unavailable_count: i64,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningCycle {
    pub id: Uuid,
    pub cycle_number: i32,
    #[schema(value_type=LearningCycleState)]
    pub state: String,
    pub total_count: i32,
    pub covered_count: i64,
    pub remaining_count: i64,
    pub available_remaining_count: i64,
    pub blocked_count: i64,
    pub earliest_day: NaiveDate,
    pub created_at: DateTime<Utc>,
    #[schema(required = true)]
    pub completed_at: Option<DateTime<Utc>>,
}
#[derive(Clone, Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct LearningPlanSource {
    pub id: Uuid,
    pub available: bool,
    #[schema(required = true)]
    pub name: Option<String>,
    #[schema(required = true)]
    pub personal_note: Option<String>,
    #[schema(required = true)]
    pub author_name: Option<String>,
    #[schema(required = true)]
    pub state: Option<String>,
    #[schema(required = true)]
    pub item_count: Option<i64>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPlan {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub mastery: Option<super::super::mastery::MasterySummary>,
    pub task: LearningTask,
    #[schema(value_type=LearningPlanMode)]
    pub mode: String,
    #[schema(required = true)]
    pub schedule: Option<LearningSchedule>,
    pub sources: Vec<LearningPlanSource>,
    #[schema(required = true)]
    pub current_cycle: Option<LearningCycle>,
    #[schema(required = true)]
    pub current_run: Option<LearningRun>,
    pub today_available_count: i64,
    #[schema(required = true)]
    pub estimated_learning_days: Option<i64>,
    #[schema(required = true)]
    pub estimate_from_day: Option<NaiveDate>,
    pub schedule_at_risk: bool,
    #[schema(value_type=LearningPlanStatus)]
    pub status: String,
    pub can_start: bool,
    pub can_start_next_cycle: bool,
    pub can_restart_blocked_cycle: bool,
    pub reasons: Vec<String>,
    pub server_time: DateTime<Utc>,
    pub business_day: NaiveDate,
    pub next_day_at: DateTime<Utc>,
    pub timezone: String,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPlanPage {
    pub items: Vec<LearningPlan>,
    pub pagination: PaginationMeta,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FeaturedLearningPlan {
    #[schema(required = true)]
    pub plan: Option<LearningPlanSummary>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPlanSummary {
    pub task: LearningTask,
    #[schema(value_type=LearningPlanMode)]
    pub mode: String,
    #[schema(value_type=LearningPlanStatus)]
    pub status: String,
    pub can_start: bool,
    #[schema(required = true)]
    pub current_cycle: Option<FeaturedCycle>,
    #[schema(required = true)]
    pub current_run: Option<FeaturedRun>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FeaturedCycle {
    #[schema(value_type=LearningCycleState)]
    pub state: String,
    pub covered_count: i64,
    pub total_count: i32,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FeaturedRun {
    pub id: Uuid,
    pub state: LearningRunState,
    pub answered_count: i64,
    pub target_count: i32,
}

impl From<LearningPlan> for LearningPlanSummary {
    fn from(plan: LearningPlan) -> Self {
        Self {
            task: plan.task,
            mode: plan.mode,
            status: plan.status,
            can_start: plan.can_start,
            current_cycle: plan.current_cycle.map(|cycle| FeaturedCycle {
                state: cycle.state,
                covered_count: cycle.covered_count,
                total_count: cycle.total_count,
            }),
            current_run: plan.current_run.map(|run| FeaturedRun {
                id: run.id,
                state: run.state,
                answered_count: run.answered_count,
                target_count: run.target_count,
            }),
        }
    }
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningCyclePage {
    pub items: Vec<LearningCycle>,
    pub pagination: PaginationMeta,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPlanRun {
    pub run: LearningRun,
    #[schema(required = true)]
    pub cycle_id: Option<Uuid>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningPlanRunPage {
    pub items: Vec<LearningPlanRun>,
    pub pagination: PaginationMeta,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningPlanMode {
    SkillV1,
    LegacyV1,
    CoverageV1,
    MasteryV1,
    AdaptiveV1,
}
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningPlanStatus {
    Archived,
    ScheduleEnded,
    CycleCompleted,
    NotStarted,
    TodayCompleted,
    SourceBlocked,
    Ready,
    ReviewWaiting,
}
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningCycleState {
    Active,
    Completed,
    Cancelled,
}

#[derive(Serialize, ToSchema)]
pub struct StartLearningRunResponse {
    #[serde(flatten)]
    pub run: LearningRun,
    /// 仅 start-page-v1 客户端接收。默认每页 50 题，另声明 first-window-v1 时可返回每页 2 题的首页，total 仍为整批题量。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub initial_questions: Option<LearningQuestionPage>,
}
