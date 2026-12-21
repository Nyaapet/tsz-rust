use crate::learning_tasks::plans::dto::PracticeQuestionType;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ClassSearch {
    pub q: Option<String>,
    #[param(minimum = 1)]
    pub page: Option<u32>,
    #[param(minimum = 1, maximum = 100)]
    pub page_size: Option<u32>,
}

#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClassNameKind {
    School,
    Class,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct ClassNameSuggestionQuery {
    pub kind: ClassNameKind,
    /// 关键词去首尾空白后最多 50 个字符，统一全半角并忽略空白后至少 2 个字符。
    pub q: String,
    /// 班名联想使用的学校名称，去首尾空白后最多 50 个字符。
    pub school_name: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ClassNameSuggestions {
    #[schema(max_items = 8)]
    pub items: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTeacherClass {
    #[schema(min_length = 1, max_length = 50)]
    pub name: String,
    /// 学校名称为单行文字，去首尾空白后最多 50 个字符；空白按 null 保存。
    pub campus_name: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateClassCampus {
    /// 学校名称为单行文字，去首尾空白后最多 50 个字符；空白按 null 保存。
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true)]
    pub campus_name: Option<String>,
}

#[derive(Serialize, FromRow, ToSchema)]
pub struct TeacherClass {
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub matched_wordlist_count: Option<i64>,
    pub missing_settings: i64,
    pub member_count: i64,
    pub wordlist_count: i64,
    pub task_count: i64,
    pub pending_count: i64,

    pub id: Uuid,
    pub name: String,
    pub code: String,
    #[schema(required = true)]
    pub campus_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassWordlistQuery {
    #[schema(min_items = 1, max_items = 100)]
    pub wordlist_ids: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct TeacherClassList {
    pub items: Vec<TeacherClass>,
    pub total: i64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema, FromRow)]
#[serde(deny_unknown_fields)]
pub struct JoinInfo {
    pub class_id: Uuid,
    pub class_name: String,
    #[schema(required = true)]
    pub campus_name: Option<String>,
    pub teacher_name: String,
    pub status: String,
}

#[derive(Clone, Serialize, Deserialize, ToSchema, FromRow)]
#[serde(deny_unknown_fields)]
pub struct ClassRequest {
    pub id: Uuid,
    pub student_name: String,
    pub avatar_url: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct ClassProgress {
    pub covered: i64,
    pub total: i64,
    pub answered: i64,
    pub correct: i64,
    pub graded: i64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassMember {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub report: Option<MemberAssignmentReport>,
    pub class_id: Uuid,
    pub id: Uuid,
    pub student_name: String,
    pub avatar_url: String,
    #[schema(required = true)]
    pub cefr_level: Option<String>,
    #[schema(required = true)]
    pub english_variant: Option<String>,
    pub joined_at: DateTime<Utc>,
    pub progress: ClassProgress,
}

#[derive(Clone, Serialize, Deserialize, ToSchema, FromRow)]
#[serde(deny_unknown_fields)]
pub struct ClassSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub interaction: Option<String>,
    pub id: Uuid,
    pub name: String,
    pub author_name: String,
    pub is_private: bool,
    pub available: bool,
    pub changed: bool,
    pub item_count: i64,
    pub custom_count: i64,
    #[schema(required = true)]
    pub min_questions: Option<i64>,
    #[schema(required = true)]
    pub max_questions: Option<i64>,
    pub like_count: i64,
    pub favorite_count: i64,
    pub tip_amount: String,
    pub other_task_count: i64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassUnit {
    pub word: String,
    pub definition: String,
    pub answered: i64,
    pub correct: i64,
    pub question_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub graded: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassStudyList {
    pub source: ClassSource,
    pub progress: ClassProgress,
    pub units: Vec<ClassUnit>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassStudy {
    pub member: ClassMember,
    pub wordlists: Vec<ClassStudyList>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema, FromRow)]
#[serde(deny_unknown_fields)]
pub struct ClassTarget {
    pub id: Uuid,
    pub name: String,
    pub member_count: i64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassTask {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub assignment_version: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub target_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub minimum_counts: Option<std::collections::BTreeMap<String, i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub report: Option<AssignmentReport>,
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub question_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_types: Option<Vec<ClassQuestionType>>,
    pub classes: Vec<ClassTarget>,
    pub item_count: i64,
    #[schema(required = true)]
    pub daily_count: Option<i64>,
    #[schema(required = true)]
    pub start_date: Option<NaiveDate>,
    #[schema(required = true)]
    pub end_date: Option<NaiveDate>,
    pub status: String,
    #[schema(required = true)]
    pub average: Option<f64>,
    #[schema(required = true)]
    pub median: Option<f64>,
    #[schema(required = true)]
    pub today: Option<f64>,
    #[schema(required = true)]
    pub accuracy: Option<f64>,
    pub completed: i64,
    pub participating: i64,
    pub started: i64,
    pub excluded: i64,
    pub blocked: bool,
    pub wordlist_count: i64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassTaskDetail {
    pub task: ClassTask,
    pub members: Vec<ClassMember>,
    pub sources: Vec<ClassSource>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDraft {
    pub name: String,
    pub class_ids: Vec<Uuid>,
    pub wordlist_ids: Vec<Uuid>,
    pub kind: String,
    pub question_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_types: Option<Vec<PracticeQuestionType>>,
    #[schema(required = true)]
    pub daily_count: Option<i64>,
    #[schema(required = true)]
    pub start_date: Option<NaiveDate>,
    #[schema(required = true)]
    pub end_date: Option<NaiveDate>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskPreview {
    pub fingerprint: String,
    pub classes: Vec<ClassTarget>,
    pub participating: i64,
    pub excluded: i64,
    pub min_questions: i64,
    pub max_questions: i64,
    pub private_count: i64,
    pub insufficient_days: bool,
    pub missing_settings: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub missing_question_types: Option<Vec<PracticeQuestionType>>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassTaskQuestionTypes {
    pub question_types: Vec<PracticeQuestionType>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourcePreview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub missing_starter_students: Option<i64>,
    pub fingerprint: String,
    pub member_count: i64,
    pub added: i64,
    pub removed: i64,
    pub private_count: i64,
    pub min_questions: i64,
    pub max_questions: i64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassSources {
    pub revision: i64,
    pub items: Vec<ClassSource>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassWork {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub assignment_version: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub batch_answered: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub batch_total: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub can_remedy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub remedy_days_left: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub invalid_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub shortfall: Option<i64>,

    pub added: i64,
    pub removed: i64,
    pub revision: i64,
    pub id: Uuid,
    pub name: String,
    pub class_names: Vec<String>,
    pub kind: String,
    pub status: String,
    pub progress: ClassProgress,
    pub today_answered: i64,
    pub today_total: i64,
    #[schema(required = true)]
    pub end_date: Option<NaiveDate>,
    pub blocked: bool,
    pub wordlists: Vec<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassExercise {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub can_skip: Option<bool>,

    pub id: Uuid,
    pub definition: String,
    pub part_of_speech: String,
    pub options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_type: Option<ClassQuestionType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub meaning_choice: Option<crate::learning_tasks::dto::LearningMeaningChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub multi_select: Option<crate::learning_tasks::dto::LearningMultiSelect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub follow_along: Option<crate::learning_tasks::dto::LearningFollowAlongQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation: Option<crate::learning_tasks::translation::LearningTranslationQuestion>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skipped: Option<bool>,

    pub correct: bool,
    pub answer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub graded: Option<bool>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassTurn {
    pub work: ClassWork,
    #[schema(required = true)]
    pub question: Option<ClassExercise>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skip: Option<bool>,

    pub question_id: Uuid,
    pub answer: String,
    pub idempotency_key: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, max_items = 6)]
    pub selected_option_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub follow_along_attempt_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct JoinList {
    pub items: Vec<JoinInfo>,
    pub total: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ClassRequests {
    pub items: Vec<ClassRequest>,
    pub total: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ClassMembers {
    pub items: Vec<ClassMember>,
    pub total: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ClassTasks {
    pub items: Vec<ClassTask>,
    pub total: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ClassWorks {
    pub items: Vec<ClassWork>,
    pub total: i64,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassCodeInput {
    pub code: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassDecision {
    pub approve: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmSources {
    pub wordlist_ids: Vec<Uuid>,
    pub refresh_ids: Vec<Uuid>,
    pub revision: i64,
    pub fingerprint: String,
    pub idempotency_key: Uuid,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublishTask {
    pub name: String,
    pub class_ids: Vec<Uuid>,
    pub wordlist_ids: Vec<Uuid>,
    pub kind: String,
    pub question_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub question_types: Option<Vec<PracticeQuestionType>>,
    #[schema(required = true)]
    pub daily_count: Option<i64>,
    #[schema(required = true)]
    pub start_date: Option<NaiveDate>,
    #[schema(required = true)]
    pub end_date: Option<NaiveDate>,
    pub fingerprint: String,
    pub idempotency_key: Uuid,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct CodeQuery {
    pub code: String,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct ClassFilter {
    pub class_id: Option<Uuid>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct StudyQuery {
    pub task_id: Option<Uuid>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct ClassWorkQuery {
    pub q: Option<String>,
    #[param(minimum = 1)]
    pub page: Option<u32>,
    #[param(minimum = 1, maximum = 100)]
    pub page_size: Option<u32>,
    /// true: 已完成或已失效；false: 其他状态；省略时返回全部任务。
    pub history: Option<bool>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct TaskQuery {
    pub q: Option<String>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub class_id: Option<Uuid>,
    /// true: 已完成或已失效；false: 其他状态；省略时返回全部任务。
    pub history: Option<bool>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in=Query)]
pub struct MemberQuery {
    pub q: Option<String>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub sort: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceEdit {
    pub wordlist_ids: Vec<Uuid>,
    pub refresh_ids: Vec<Uuid>,
    pub revision: i64,
}

#[derive(Serialize, FromRow, ToSchema)]
pub struct StudentClass {
    pub id: Uuid,
    pub name: String,
    #[schema(required = true)]
    pub campus_name: Option<String>,
    pub teacher_name: String,
    #[schema(required = true)]
    pub code: Option<String>,
    pub membership_id: Uuid,
    pub joined_at: DateTime<Utc>,
    pub active: bool,
    pub member_count: i64,
    pub wordlist_count: i64,
    pub task_count: i64,
}

#[derive(Serialize, ToSchema)]
pub struct StudentClasses {
    pub items: Vec<StudentClass>,
    pub total: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaveStudentClass {
    pub membership_id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub struct StudentClassTask {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub created_at: DateTime<Utc>,
    #[schema(required = true)]
    pub start_date: Option<NaiveDate>,
    #[schema(required = true)]
    pub end_date: Option<NaiveDate>,
    #[schema(required = true)]
    pub daily_count: Option<i64>,
    #[schema(required = true)]
    pub work: Option<ClassWork>,
}

#[derive(Serialize, ToSchema)]
pub struct StudentClassTasks {
    pub items: Vec<StudentClassTask>,
    pub total: i64,
}

#[derive(Serialize, ToSchema, FromRow)]
pub struct StudentClassSource {
    pub id: Uuid,
    pub name: String,
    pub author_name: String,
    pub is_private: bool,
    pub available: bool,
    pub item_count: i64,
    pub custom_count: i64,
    pub total: i64,
    pub covered: i64,
    /// none, own, platform or public according to the current publication and grant.
    pub interaction: String,
}

#[derive(Serialize, ToSchema)]
pub struct StudentClassSources {
    pub items: Vec<StudentClassSource>,
    pub total: i64,
}

#[derive(Serialize, ToSchema, FromRow)]
pub struct StudentClassUnit {
    pub word: String,
    pub definition: String,
    pub covered: bool,
}

#[derive(Serialize, ToSchema)]
pub struct StudentClassReading {
    pub source: StudentClassSource,
    pub units: Vec<StudentClassUnit>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StudentClassMember {
    pub id: Uuid,
    pub student_name: String,
    pub avatar_url: String,
    #[schema(required = true)]
    pub cefr_level: Option<String>,
    #[schema(required = true)]
    pub english_variant: Option<String>,
    #[schema(required = true)]
    pub progress: Option<i64>,
    #[schema(required = true)]
    pub accuracy: Option<i64>,
    #[schema(required = true)]
    pub rank: Option<i64>,
    pub is_me: bool,
}

#[derive(Serialize, ToSchema, FromRow)]
pub struct StudentClassMembers {
    #[sqlx(json)]
    pub items: Vec<StudentClassMember>,
    pub total: i64,
    #[schema(required = true)]
    pub my_rank: Option<i64>,
    pub my_tied: bool,
    pub my_page: i64,
    pub has_task: bool,
}

#[derive(
    Serialize, Deserialize, ToSchema, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
#[serde(rename_all = "snake_case")]
pub enum ClassQuestionType {
    SingleChoice,
    MultiSelect,
    Spelling,
    FollowAlong,
    Translation,
    Dictation,
}

impl ClassQuestionType {
    pub(super) fn legacy(self) -> Option<PracticeQuestionType> {
        Some(match self {
            Self::SingleChoice => PracticeQuestionType::SingleChoice,
            Self::MultiSelect => PracticeQuestionType::MultiSelect,
            Self::Spelling => PracticeQuestionType::Spelling,
            Self::FollowAlong => PracticeQuestionType::FollowAlong,
            Self::Translation => PracticeQuestionType::Translation,
            Self::Dictation => return None,
        })
    }
}
#[derive(Serialize, ToSchema)]
pub struct ClassTaskQuestionTypesV2 {
    pub assignment_version: i16,
    pub question_types: Vec<ClassQuestionType>,
    pub business_day: NaiveDate,
    pub max_daily_count: i64,
    pub max_classes: i64,
    pub max_wordlists: i64,
}

#[derive(Serialize, Deserialize, ToSchema, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentTarget {
    Classes,
    Members,
}

#[derive(Serialize, Deserialize, ToSchema, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMode {
    Estimate,
    Confirm,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AssignmentDraft {
    #[serde(default)]
    pub name: String,
    pub kind: String,
    pub target_type: AssignmentTarget,
    pub class_ids: Vec<Uuid>,
    pub member_ids: Vec<Uuid>,
    pub wordlist_ids: Vec<Uuid>,
    pub question_type: String,
    pub question_types: Vec<ClassQuestionType>,
    #[serde(default)]
    #[schema(value_type=std::collections::BTreeMap<String,i64>)]
    pub minimum_counts: std::collections::BTreeMap<ClassQuestionType, i64>,
    #[schema(required = true)]
    pub daily_count: Option<i64>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct TaskDraftV2 {
    pub mode: PreviewMode,
    #[serde(flatten)]
    #[schema(inline)]
    pub draft: AssignmentDraft,
}
#[derive(Serialize, Deserialize, ToSchema)]
pub struct PublishTaskV2 {
    #[serde(flatten)]
    #[schema(inline)]
    pub draft: AssignmentDraft,
    pub fingerprint: String,
    pub idempotency_key: Uuid,
    pub confirm_partial: bool,
    pub confirmed_private_class_ids: Vec<Uuid>,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskPreviewMembersInput {
    pub draft: TaskDraftV2,
    pub preview_revision: String,
    pub page: u32,
    pub page_size: u32,
    pub excluded_only: bool,
}
#[derive(Serialize, ToSchema)]
pub struct AssignmentMember {
    pub student_name: String,
    pub member_ids: Vec<Uuid>,
    pub class_ids: Vec<Uuid>,
    #[schema(required = true)]
    pub reason: Option<String>,
    #[schema(required = true)]
    pub cefr_level: Option<String>,
    #[schema(required = true)]
    pub english_variant: Option<String>,
}
#[derive(Serialize, ToSchema)]
pub struct TaskPreviewMembers {
    pub total: i64,
    pub items: Vec<AssignmentMember>,
}
#[derive(Serialize, ToSchema)]
pub struct AssignmentClass {
    pub id: Uuid,
    pub name: String,
    pub member_count: i64,
    pub selected_count: i64,
    pub participating: i64,
    pub excluded: i64,
}
#[derive(Serialize, ToSchema)]
pub struct AssignmentGap {
    pub question_type: ClassQuestionType,
    pub required: i64,
    pub actual: i64,
    pub reason: String,
}
#[derive(Serialize, ToSchema)]
pub struct AssignmentGroup {
    pub cefr_level: String,
    pub english_variant: String,
    pub student_count: i64,
    pub total_questions: i64,
    #[schema(value_type=std::collections::BTreeMap<String,i64>)]
    pub assigned_counts: std::collections::BTreeMap<ClassQuestionType, i64>,
    pub gaps: Vec<AssignmentGap>,
}
#[derive(Serialize, ToSchema)]
pub struct AssignmentExclusion {
    pub reason: String,
    pub count: i64,
}
#[derive(Serialize, ToSchema)]
pub struct AssignmentSource {
    pub id: Uuid,
    pub name: String,
    pub author_name: String,
    pub item_count: i64,
    pub custom_count: i64,
    pub is_private: bool,
}
#[derive(Serialize, ToSchema)]
pub struct TaskPreviewV2 {
    pub sources: Vec<AssignmentSource>,
    #[schema(required = true)]
    pub fingerprint: Option<String>,
    pub preview_revision: String,
    pub business_day: NaiveDate,
    pub selected_count: i64,
    pub participating: i64,
    pub excluded: i64,
    pub missing_settings: i64,
    pub min_questions: i64,
    pub max_questions: i64,
    pub private_count: i64,
    pub insufficient_days: bool,
    pub can_publish: bool,
    #[schema(required = true)]
    pub min_learning_days: Option<i64>,
    #[schema(required = true)]
    pub max_learning_days: Option<i64>,
    pub required_private_class_ids: Vec<Uuid>,
    pub missing_question_types: Vec<ClassQuestionType>,
    pub classes: Vec<AssignmentClass>,
    pub groups: Vec<AssignmentGroup>,
    pub exclusions: Vec<AssignmentExclusion>,
    pub blocking_reasons: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(untagged)]
pub enum AssignmentPreviewRequest {
    Current(TaskDraftV2),
    Legacy(TaskDraft),
}
#[derive(Deserialize, ToSchema)]
#[serde(untagged)]
pub enum PublicationRequest {
    Current(PublishTaskV2),
    Legacy(PublishTask),
}
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum AssignmentPreviewResponse {
    Current(Box<TaskPreviewV2>),
    Legacy(TaskPreview),
}
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum AssignmentCapabilities {
    Current(ClassTaskQuestionTypesV2),
    Legacy(ClassTaskQuestionTypes),
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EndClassTask {
    pub expected_revision: i64,
    pub idempotency_key: Uuid,
}

#[derive(Clone, Serialize, Deserialize, ToSchema, FromRow, Default)]
#[serde(deny_unknown_fields)]
pub struct ClassTypeReport {
    pub question_type: String,
    pub total: i64,
    pub answered: i64,
    pub correct: i64,
    pub graded: i64,
    pub ungraded: i64,
    pub skipped: i64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AssignmentReport {
    pub revision: i64,
    pub published: i64,
    pub active: i64,
    pub unstarted: i64,
    pub partial: i64,
    pub blocked_count: i64,
    pub shortfall: i64,
    pub exclusions: std::collections::BTreeMap<String, i64>,
    pub by_type: Vec<ClassTypeReport>,
    pub can_end: bool,
    pub end_affected: i64,
    pub end_unfinished: i64,
    #[schema(required = true)]
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberAssignmentReport {
    pub status: String,
    pub today_answered: i64,
    pub today_total: i64,
    pub invalid_count: i64,
    pub shortfall: i64,
    pub by_type: Vec<ClassTypeReport>,
}
