//! Sentence translation uses the learning run for progress and settlement.
mod review;
mod source;
pub(crate) mod steps;

pub(crate) use review::{ReviewAdmission, Reviewer};
pub(super) use source::{
    candidates, chinese_clue, choice_example, prompt, rotate_review_examples,
    rotate_skill_examples, skill_candidates,
};
pub(crate) use source::{project as scoped_candidates, rotate_remedy};
pub use steps::submit;

use crate::lexicon_next::sentence_model::NextSentenceTranslationStyle;
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

pub(crate) const KIND: &str = "translation_zh_to_en";
pub(super) const GRADING: &str = "sentence_translation_v1";

pub(crate) fn capable(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|item| item.trim() == "translation-v1"))
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TranslationClue {
    pub text: String,
    pub style: NextSentenceTranslationStyle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationExample {
    pub sentence_id: Uuid,
    pub clues: Vec<TranslationClue>,
    pub reference: String,
    pub exact_alternatives: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_answers: Vec<String>,
    pub target_word: String,
    pub target_forms: Vec<String>,
    pub part_of_speech: String,
    pub sense_definition: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranslationJudgment {
    Correct,
    NeedsWork,
    Uncertain,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TranslationAssessment {
    pub meaning: TranslationJudgment,
    pub target_usage: TranslationJudgment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub comment: Option<String>,
}

impl TranslationAssessment {
    fn uncertain() -> Self {
        Self {
            meaning: TranslationJudgment::Uncertain,
            target_usage: TranslationJudgment::Uncertain,
            comment: None,
        }
    }

    pub(super) fn independent_use(&self) -> bool {
        self.meaning == TranslationJudgment::Correct
            && self.target_usage == TranslationJudgment::Correct
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranslationStage {
    Answer,
    Checking,
    Rewrite,
    Review,
    Complete,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningTranslationQuestion {
    pub clues: Vec<TranslationClue>,
    pub stage: TranslationStage,
    pub can_retry: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub target_word: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub part_of_speech: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub first_answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub first_assessment: Option<TranslationAssessment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rewrite_answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rewrite_assessment: Option<TranslationAssessment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reference: Option<String>,
}

#[derive(Default, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningTranslationSummary {
    pub question_count: i64,
    pub meaning_correct_count: i64,
    pub meaning_needs_work_count: i64,
    pub skipped_count: i64,
    pub uncertain_count: i64,
    pub independent_count: i64,
    pub assisted_count: i64,
}

const MAX_CHECKS: u8 = 2;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct TranslationProgress {
    first: Option<Check>,
    rewrite: Option<Check>,
    requests: Vec<(Uuid, Vec<u8>)>,
    completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Check {
    answer: String,
    assessment: Option<TranslationAssessment>,
    retryable: bool,
    review_until: DateTime<Utc>,
    review_id: Uuid,
    attempts: u8,
}

impl Check {
    fn pending(&self, now: DateTime<Utc>) -> bool {
        self.assessment.is_none() && self.review_until > now
    }

    fn can_retry(&self, now: DateTime<Utc>) -> bool {
        self.attempts < MAX_CHECKS
            && !self.pending(now)
            && (self.retryable || self.assessment.is_none())
    }
}

pub(super) struct TranslationSkillGrade {
    pub graded: bool,
    pub unresolved_usage: bool,
    pub independent_use: bool,
    pub assisted_use: bool,
}

impl TranslationProgress {
    pub(super) fn skill_grade(&self) -> TranslationSkillGrade {
        let first = self
            .first
            .as_ref()
            .and_then(|check| check.assessment.as_ref());
        let rewrite = self
            .rewrite
            .as_ref()
            .and_then(|check| check.assessment.as_ref());
        TranslationSkillGrade {
            // Explicitly revealing without submitting means "I don't know".
            // A missing or inconclusive review of an actual submission is ungraded.
            graded: self.completed
                && (self.first.is_none()
                    || first.is_some_and(|a| a.meaning != TranslationJudgment::Uncertain)),
            unresolved_usage: first.is_some_and(|a| {
                a.meaning == TranslationJudgment::Correct
                    && a.target_usage == TranslationJudgment::Uncertain
            }) && !rewrite.is_some_and(TranslationAssessment::independent_use),
            independent_use: first.is_some_and(TranslationAssessment::independent_use),
            assisted_use: rewrite.is_some_and(TranslationAssessment::independent_use),
        }
    }

    pub(crate) fn settle_assignment_review(
        &mut self,
        assessment: Option<TranslationAssessment>,
        closed: bool,
    ) {
        self.accept_review(assessment);
        // A learner cannot request a rewrite or reveal after early closure.
        // Preserve the accepted submission, including an inconclusive review.
        self.completed |= closed;
    }

    pub(crate) fn assignment_grade(&self, remedy: bool) -> Option<(bool, bool)> {
        // A rewrite is feedback. Freeze the first accepted evaluation before
        // exposing the target, even when the learner leaves at this point.
        if !self.completed {
            let check = self.first.as_ref()?;
            let assessment = check.assessment.as_ref()?;
            if remedy || check.retryable {
                return None;
            }
            let graded = assessment.meaning == TranslationJudgment::NeedsWork
                || (assessment.meaning == TranslationJudgment::Correct
                    && assessment.target_usage != TranslationJudgment::Uncertain);
            return Some((assessment.independent_use(), graded));
        }
        if remedy {
            let grade = self.remedy_grade();
            return Some((grade.unwrap_or(false), grade.is_some()));
        }
        let grade = self.skill_grade();
        Some((
            grade.independent_use,
            grade.graded && !grade.unresolved_usage,
        ))
    }

    fn remedy_grade(&self) -> Option<bool> {
        if !self.completed {
            return None;
        }
        let Some(check) = self.rewrite.as_ref().or(self.first.as_ref()) else {
            return Some(false);
        };
        let outcome = check.assessment.as_ref()?;
        match (outcome.meaning, outcome.target_usage) {
            (TranslationJudgment::Correct, TranslationJudgment::Correct) => Some(true),
            (TranslationJudgment::NeedsWork, _)
            | (TranslationJudgment::Correct, TranslationJudgment::NeedsWork) => Some(false),
            _ => None,
        }
    }

    fn stage(&self, now: DateTime<Utc>) -> TranslationStage {
        if self.completed {
            return TranslationStage::Complete;
        }
        let Some(first) = &self.first else {
            return TranslationStage::Answer;
        };
        let check = self.rewrite.as_ref().unwrap_or(first);
        if check.pending(now) {
            TranslationStage::Checking
        } else if self.rewrite.is_none()
            && first.assessment.as_ref().is_some_and(|a| {
                a.meaning != TranslationJudgment::Uncertain && !a.independent_use()
            })
        {
            TranslationStage::Rewrite
        } else {
            TranslationStage::Review
        }
    }

    pub(crate) fn view(
        &self,
        example: &TranslationExample,
        now: DateTime<Utc>,
    ) -> LearningTranslationQuestion {
        let stage = self.stage(now);
        let target_visible = matches!(
            stage,
            TranslationStage::Rewrite | TranslationStage::Complete
        ) || self.rewrite.is_some();
        let active_check = self.rewrite.as_ref().or(self.first.as_ref());
        LearningTranslationQuestion {
            clues: if self.completed {
                example.clues.clone()
            } else {
                example.clues.first().cloned().into_iter().collect()
            },
            stage,
            can_retry: stage == TranslationStage::Review
                && active_check.is_some_and(|check| check.can_retry(now)),
            target_word: target_visible.then(|| example.target_word.clone()),
            part_of_speech: target_visible.then(|| example.part_of_speech.clone()),
            first_answer: self.first.as_ref().map(|c| c.answer.clone()),
            first_assessment: self.first.as_ref().and_then(|c| c.assessment.clone()),
            rewrite_answer: self.rewrite.as_ref().map(|c| c.answer.clone()),
            rewrite_assessment: self.rewrite.as_ref().and_then(|c| c.assessment.clone()),
            reference: self.completed.then(|| example.reference.clone()),
        }
    }

    pub(super) fn count(&self, summary: &mut LearningTranslationSummary) {
        if !self.completed {
            return;
        }
        match &self.first {
            None => summary.skipped_count += 1,
            Some(check) => {
                let outcome = check.assessment.as_ref();
                match outcome.map(|result| result.meaning) {
                    Some(TranslationJudgment::Correct) => summary.meaning_correct_count += 1,
                    Some(TranslationJudgment::NeedsWork) => summary.meaning_needs_work_count += 1,
                    Some(TranslationJudgment::Uncertain) | None => summary.uncertain_count += 1,
                }
                if outcome.is_some_and(TranslationAssessment::independent_use) {
                    summary.independent_count += 1;
                }
            }
        }
        if self
            .rewrite
            .as_ref()
            .and_then(|c| c.assessment.as_ref())
            .is_some_and(TranslationAssessment::independent_use)
        {
            summary.assisted_count += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::steps::SubmitLearningTranslation;
    use super::*;
    use serde_json::json;
    fn example() -> TranslationExample {
        TranslationExample {
            sentence_id: Uuid::now_v7(),
            clues: vec![
                TranslationClue {
                    text: "请居中放置。".into(),
                    style: NextSentenceTranslationStyle::WordForWord,
                },
                TranslationClue {
                    text: "把它放在正中央。".into(),
                    style: NextSentenceTranslationStyle::BalancedFluency,
                },
            ],
            reference: "Centre it.".into(),
            exact_alternatives: vec![],
            verified_answers: vec!["Centre it.".into()],
            target_word: "centre".into(),
            target_forms: vec!["centre".into()],
            part_of_speech: "verb".into(),
            sense_definition: "使居中".into(),
        }
    }
    fn request(action: &str, answer: Option<&str>) -> SubmitLearningTranslation {
        serde_json::from_value(
            json!({"action":action,"answer":answer,"idempotency_key":Uuid::now_v7()}),
        )
        .unwrap()
    }

    #[test]
    fn completion_exposes_other_authorized_clues_only_after_settlement() {
        let mut p = TranslationProgress::default();
        let now = Utc::now();
        let example = example();
        let before = p.view(&example, now);
        assert_eq!(before.clues.len(), 1);
        assert!(before.reference.is_none());
        assert!(
            p.apply(request("submit", Some("Centre it.")), &example, now)
                .unwrap()
                .is_none()
        );
        let completed = p.view(&example, now);
        assert_eq!(completed.reference.as_deref(), Some("Centre it."));
        assert_eq!(
            completed
                .clues
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            ["请居中放置。", "把它放在正中央。"]
        );
    }
    #[test]
    fn review_lease_rejects_expiry_supersession_and_late_response() {
        let mut p = TranslationProgress::default();
        let now = Utc::now();
        let example = example();
        let first = p
            .apply(
                request("submit", Some("Put it at the centre.")),
                &example,
                now,
            )
            .unwrap()
            .unwrap();
        assert!(p.review_is_live(first.id, now));
        let expired = now + chrono::Duration::seconds(13);
        assert!(!p.review_is_live(first.id, expired));
        assert!(p.view(&example, expired).can_retry);
        let retry = p
            .apply(request("retry", None), &example, expired)
            .unwrap()
            .unwrap();
        assert!(!p.review_is_live(first.id, expired));
        assert!(p.review_is_live(retry.id, expired));
        p.apply(request("reveal", None), &example, expired).unwrap();
        assert!(!p.review_is_live(retry.id, expired));
        let mut summary = LearningTranslationSummary::default();
        p.count(&mut summary);
        assert_eq!(
            (summary.uncertain_count, summary.meaning_needs_work_count),
            (1, 0)
        );
    }
}
