//! Supply is counted before mixed allocation. The first batch uses the run's
//! existing word deduplication rule against the new cycle's ordered candidates.
use super::{
    dto::{
        ExtraQuestions, PracticeQuestionType as Kind, PracticeReadinessReason as Reason,
        PracticeTypeReadiness, PreviewLearningPlan,
    },
    mixed_questions::selected_types,
};
use crate::learning_tasks::question::{Candidate, CandidatePool};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use uuid::Uuid;

#[derive(Clone, Default)]
pub(crate) struct TypeSupply {
    pub(crate) count: i64,
    reasons: BTreeSet<Reason>,
}

impl TypeSupply {
    pub(crate) fn counted(count: usize) -> Self {
        Self {
            count: count as i64,
            reasons: BTreeSet::new(),
        }
    }

    pub(crate) fn choice(
        count: usize,
        failures: &std::collections::HashMap<String, String>,
    ) -> Self {
        let reasons = failures
            .values()
            .filter_map(|failure| {
                Some(match failure.as_str() {
                    "missing_structure" => Reason::MissingStructure,
                    "insufficient_correct_options" => Reason::InsufficientCorrectOptions,
                    "overlapping_correct_options" => Reason::OverlappingCorrectOptions,
                    "preparing_distractors" => Reason::PreparingDistractors,
                    "evidence_incomplete" => Reason::EvidenceIncomplete,
                    "target_unaligned" => Reason::TargetUnaligned,
                    "insufficient_distractors" => Reason::InsufficientDistractors,
                    _ => return None,
                })
            })
            .collect();
        Self {
            count: count as i64,
            reasons,
        }
    }
}

impl Kind {
    pub(in crate::learning_tasks) fn from_candidate(candidate: &Candidate) -> Self {
        Self::from_answer(&candidate.answer)
    }

    pub(in crate::learning_tasks) fn from_answer(
        answer: &crate::learning_tasks::question::AnswerSnapshot,
    ) -> Self {
        if answer.follow_along.is_some() {
            Self::FollowAlong
        } else if answer.translation.is_some() {
            Self::Translation
        } else if answer.multi_select.is_some() {
            Self::MultiSelect
        } else if answer.choice.is_some() {
            Self::SingleChoice
        } else {
            Self::Spelling
        }
    }
}

pub(super) fn mastery_batch<T>(
    items: impl Iterator<Item = T>,
    daily_question_count: Option<i32>,
    entry_key: impl Fn(&T) -> (Option<Uuid>, Option<(Uuid, Uuid)>),
) -> impl Iterator<Item = T> {
    let mut seen = HashSet::new();
    items
        .filter(move |item| seen.insert(entry_key(item)))
        .take(daily_question_count.unwrap_or(20).min(20) as usize)
}

pub(super) fn preview(
    input: &PreviewLearningPlan,
    pool: &CandidatePool,
) -> Vec<PracticeTypeReadiness> {
    let mut first_batch = BTreeMap::<Kind, i64>::new();
    for candidate in mastery_batch(pool.candidates.iter(), input.daily_question_count, |c| {
        (
            c.entry_id,
            c.custom_item_id.map(|item| (c.source_wordlist_id, item)),
        )
    }) {
        *first_batch
            .entry(Kind::from_candidate(candidate))
            .or_default() += 1;
    }
    let extra = ExtraQuestions {
        prepare_multiselect_review: false,
        follow_along: input.follow_along_mode,
        translation: input.translation_mode,
    };
    let kinds = selected_types(
        input.question_type.as_deref(),
        input.choice_policy.as_deref(),
        extra,
    );
    kinds
        .into_iter()
        .map(|question_type| {
            let supply = pool.practice_supply.get(&question_type);
            let source_count = supply.map_or(0, |s| s.count);
            let first_batch_count = first_batch.get(&question_type).copied().unwrap_or(0);
            let reasons = if first_batch_count > 0 {
                vec![]
            } else if source_count > 0 {
                vec![Reason::NotInFirstBatch]
            } else if let Some(supply) = supply.filter(|s| !s.reasons.is_empty()) {
                supply.reasons.iter().copied().collect()
            } else {
                vec![match question_type {
                    Kind::SingleChoice | Kind::MultiSelect => Reason::NoEligibleSource,
                    Kind::Spelling => Reason::MissingSpellingClue,
                    Kind::FollowAlong => Reason::MissingOfficialAudio,
                    Kind::Translation => Reason::MissingTranslationExample,
                }]
            };
            PracticeTypeReadiness {
                question_type,
                source_count,
                first_batch_count,
                reasons,
            }
        })
        .collect()
}
