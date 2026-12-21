//! Versioned personal practice. A frozen cycle unit represents one skill for one goal.
//! Main answers and optional corrections have separate lifetimes.
mod choices;
pub(crate) mod custom;
pub(crate) mod dictation;
mod eligibility;
mod frequency;
mod inventory;
mod mastery;
mod recognition;
pub(crate) mod remedies;
mod schedule;
mod spelling;
mod store;
use super::{
    dto::LearningTaskType,
    plans::dto::PreviewLearningPlan,
    repository::{Tx, invalid},
};
use crate::{error::AppError, question_bank::learning as choice};
pub(crate) use inventory::{prepare, prepare_in_context};
pub(super) fn recognition_keys(c: &super::question::Candidate) -> Vec<String> {
    inventory::recognition(
        c,
        schedule::Kind::parse(c.unit_key.rsplit_once('#').map_or("", |(_, k)| k)),
    )
}
use serde::{Deserialize, Serialize};
pub(crate) use store::{freeze_slots, groups, progress, record, register, select_units};
pub(crate) use store::{replacement_budget, resume_preview, rotate_choices};
use utoipa::ToSchema;
pub(crate) const MODE: &str = "skill_v1";

pub(crate) fn capable(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|s| s.to_str().ok())
        .is_some_and(|s| s.split(',').any(|v| v.trim() == "skill-practice-v1"))
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkillEntry {
    Plan,
    Wordlist,
}
#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillConfig {
    #[serde(skip)]
    #[schema(ignore)]
    pub(crate) text: bool,
    pub entry: SkillEntry,
    pub question_types: Vec<SkillKind>,
}
#[derive(Clone, Copy, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkillKind {
    SingleChoice,
    MultiSelect,
    Translation,
    Spelling,
    Dictation,
}
pub(crate) fn dictation_capable(headers: &axum::http::HeaderMap) -> bool {
    super::plans::handler::has_capability(headers, "dictation-v1")
}
pub(crate) async fn dictation_enabled(
    state: &crate::state::AppState,
    headers: &axum::http::HeaderMap,
) -> Result<bool, AppError> {
    if !state.learning_skills_enabled
        || !capable(headers)
        || !dictation_capable(headers)
        || !super::plans::handler::has_capability(headers, "skill-text-v1")
    {
        return Ok(false);
    }
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM learning_dictation_materials WHERE enabled)")
        .fetch_one(&state.pool)
        .await
        .map_err(AppError::internal)
}
impl SkillConfig {
    pub(crate) fn direct(&self) -> bool {
        self.entry == SkillEntry::Wordlist
    }
    pub(crate) fn stored(&self) -> (&'static str, Option<&'static str>) {
        if self
            .question_types
            .iter()
            .any(|k| matches!(k, SkillKind::SingleChoice | SkillKind::MultiSelect))
        {
            (
                choice::CHOICE_EN_TO_ZH,
                Some(if self.question_types.contains(&SkillKind::Spelling) {
                    choice::MIXED_POLICY
                } else {
                    choice::STRICT_POLICY
                }),
            )
        } else {
            (choice::FORM_SPELLING, None)
        }
    }
}
pub(crate) fn validate(plan: &PreviewLearningPlan) -> Result<(), AppError> {
    let active = plan.practice_mode.as_deref() == Some(MODE);
    if active != plan.skill_config.is_some() {
        return Err(invalid("练习模式与配置不匹配"));
    }
    if let Some(config) = &plan.skill_config {
        let kinds = &config.question_types;
        if kinds.is_empty()
            || kinds.len() > 4
            || (kinds.contains(&SkillKind::Dictation) && (!config.text || kinds.len() != 1))
            || kinds
                .iter()
                .enumerate()
                .any(|(i, k)| kinds[..i].contains(k))
            || (!config.text
                && kinds
                    .iter()
                    .any(|k| matches!(k, SkillKind::MultiSelect | SkillKind::Translation)))
            || plan.question_type.is_some()
            || plan.choice_policy.is_some()
            || plan.follow_along_mode.is_some()
            || plan.translation_mode.is_some()
            || plan.reuse_active
            || plan.weak_from_run_id.is_some() && !config.direct()
            || (config.direct()
                && (plan.task_type != LearningTaskType::Longterm
                    || plan.wordlist_ids.len() != 1
                    || plan.schedule.is_some()))
        {
            return Err(invalid("请选择有效的考点练习题型与范围"));
        }
    }
    Ok(())
}
#[derive(Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillGroup {
    pub kind: String,
    pub size: i32,
}
#[derive(Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillPreview {
    #[serde(skip)]
    #[schema(ignore)]
    pub(crate) frequencies: Vec<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub legacy_resume_run_id: Option<uuid::Uuid>,
    pub goal_count: i32,
    pub main_count: i32,
    pub due_count: i32,
    pub new_count: i32,
    pub groups: Vec<SkillGroup>,
    pub exclusions: Vec<SkillExclusion>,
}
#[derive(Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillExclusion {
    pub reason: String,
    pub count: i64,
}
#[derive(Clone, Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct SkillProgress {
    pub main_total: i64,
    pub main_answered: i64,
    pub graded_count: i64,
    pub first_correct: i64,
    pub independent_correct: i64,
    pub ungraded_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub meaning_correct: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub independent_use: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub assisted_use: Option<i64>,

    pub remedy_count: i64,
    pub remedy_remaining: i64,
    pub corrected_count: i64,
    pub goal_count: i64,
    pub covered_goals: i64,
    pub mastered_skills: i64,
}

#[test]
fn dictation_is_a_separate_negotiated_skill() {
    let kind: SkillKind = serde_json::from_str("\"dictation\"").unwrap();
    assert!(schedule::Kind::parse("dictation").wire() == kind);
    assert_eq!(schedule::Kind::parse("dictation").name(), "dictation");
    let mut plan: PreviewLearningPlan = serde_json::from_value(serde_json::json!({
        "practice_mode":"skill_v1","task_type":"longterm",
        "wordlist_ids":[uuid::Uuid::now_v7()],"daily_question_count":null,
        "schedule":null,"skill_config":{"entry":"plan","question_types":["dictation"]}
    }))
    .unwrap();
    assert!(validate(&plan).is_err());
    plan.skill_config.as_mut().unwrap().text = true;
    assert!(validate(&plan).is_ok());
    plan.skill_config
        .as_mut()
        .unwrap()
        .question_types
        .push(SkillKind::Spelling);
    assert!(validate(&plan).is_err());
}
