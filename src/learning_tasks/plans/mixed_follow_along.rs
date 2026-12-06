//! Convert authorized lexical units into the selected mix without duplicating targets.
use super::{dto::FollowAlongMode, *};
use crate::{
    follow_along::{
        dto::FollowAlongLocale,
        source::{TaskPrompt, task_prompts},
    },
    question_bank::learning as choice,
};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    FollowAlong,
    Choice,
    MultiSelect,
    Spelling,
}

impl Kind {
    fn existing(unit: &Unit) -> Self {
        let snapshot = &unit.question.answer_snapshot;
        [
            ("follow_along", Self::FollowAlong),
            ("multi_select", Self::MultiSelect),
            ("choice", Self::Choice),
        ]
        .into_iter()
        .find_map(|(key, kind)| {
            snapshot
                .get(key)
                .is_some_and(serde_json::Value::is_object)
                .then_some(kind)
        })
        .unwrap_or(Self::Spelling)
    }

    fn configured(candidate: &Candidate) -> Self {
        if candidate.answer.multi_select.is_some() {
            Self::MultiSelect
        } else if candidate.answer.choice.is_some() {
            Self::Choice
        } else {
            Self::Spelling
        }
    }
}

struct Slot {
    base: Candidate,
    configured: Option<Candidate>,
    spoken: Option<TaskPrompt>,
    legacy_spelling: bool,
}

impl Slot {
    fn supports(&self, kind: Kind) -> bool {
        match kind {
            Kind::FollowAlong => self.spoken.is_some(),
            _ => {
                (kind == Kind::Spelling && self.legacy_spelling)
                    || self
                        .configured
                        .as_ref()
                        .is_some_and(|c| Kind::configured(c) == kind)
            }
        }
    }

    fn take(mut self, kind: Kind) -> Candidate {
        match kind {
            Kind::FollowAlong => {
                self.base.answer.follow_along = self.spoken.take();
                self.base.answer.choice = None;
                self.base.answer.multi_select = None;
                self.base.answer.multi_select_variants.clear();
                self.base.answer.form_spelling = false;
                self.base.answer.spelling_phonetic = None;
                self.base
            }
            Kind::Spelling if self.legacy_spelling => self.base,
            _ => self
                .configured
                .take()
                .expect("selected a configured exercise"),
        }
    }
}

fn interleave(mut slots: Vec<Option<Slot>>, kinds: &[Kind]) -> Vec<Candidate> {
    let mut chosen = Vec::with_capacity(slots.len());
    let mut followed = HashSet::new();
    let mut seen = HashSet::new();
    loop {
        let before = chosen.len();
        for &kind in kinds {
            // Consume a target with fewer alternatives first. For example, choosing
            // spelling must leave choice- and audio-capable words for their turns.
            let next = slots
                .iter_mut()
                .filter(|slot| {
                    slot.as_ref().is_some_and(|slot| {
                        slot.supports(kind)
                            && (!matches!(kind, Kind::FollowAlong)
                                || !followed.contains(&slot.base.entry_id))
                    })
                })
                .min_by_key(|slot| {
                    let slot = slot.as_ref().expect("slot is available");
                    (
                        slot.base
                            .entry_id
                            .is_some_and(|entry| seen.contains(&entry)),
                        kinds.iter().filter(|&&kind| slot.supports(kind)).count(),
                    )
                });
            if let Some(slot) = next {
                let candidate = slot.take().expect("selected a candidate").take(kind);
                seen.extend(candidate.entry_id);
                if matches!(kind, Kind::FollowAlong) {
                    followed.insert(candidate.entry_id);
                }
                chosen.push(candidate);
            }
        }
        if chosen.len() == before {
            break;
        }
    }
    chosen
}

pub(in crate::learning_tasks) async fn pool(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    question_type: Option<&str>,
    policy: Option<&str>,
    mode: FollowAlongMode,
) -> Result<CandidatePool, AppError> {
    let (mut result, slots, kinds) =
        available_slots(tx, access, context, question_type, policy, mode).await?;
    result.candidates = interleave(slots.into_iter().map(Some).collect(), &kinds);
    if result.choice_preview.is_some() {
        // A target assigned to follow-along is part of the plan's usable scope.
        service::strict_choice_preview(&mut result, access, context)?;
    }
    Ok(result)
}

pub(super) async fn refresh_pool(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    question_type: Option<&str>,
    policy: Option<&str>,
    mode: FollowAlongMode,
    units: &[Unit],
) -> Result<CandidatePool, AppError> {
    let (mut result, slots, kinds) =
        available_slots(tx, access, context, question_type, policy, mode).await?;
    let mut by_key: HashMap<_, _> = slots
        .into_iter()
        .map(|slot| (slot.base.unit_key.clone(), slot))
        .collect();
    let mut followed = HashSet::new();
    let mut fallback = Vec::new();
    // Reserve every valid original assignment before reassigning an invalid one.
    for unit in units {
        let Some(slot) = by_key.remove(&unit.unit_key) else {
            continue;
        };
        let previous = Kind::existing(unit);
        if kinds.contains(&previous) && slot.supports(previous) {
            if previous == Kind::FollowAlong {
                followed.insert(slot.base.entry_id);
            }
            result.candidates.push(slot.take(previous));
        } else {
            fallback.push(slot);
        }
    }
    for slot in fallback {
        if let Some(kind) = kinds.iter().copied().find(|&kind| {
            slot.supports(kind)
                && (kind != Kind::FollowAlong || !followed.contains(&slot.base.entry_id))
        }) {
            if kind == Kind::FollowAlong {
                followed.insert(slot.base.entry_id);
            }
            result.candidates.push(slot.take(kind));
        }
    }
    Ok(result)
}

async fn available_slots(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    question_type: Option<&str>,
    policy: Option<&str>,
    mode: FollowAlongMode,
) -> Result<(CandidatePool, Vec<Slot>, Vec<Kind>), AppError> {
    let mixed = matches!(mode, FollowAlongMode::MixedV1);
    let multi = question_type == Some(choice::MULTI_SELECT);
    let structured = multi || question_type == Some(choice::FORM_SPELLING);
    let include_choice = mixed
        && if multi {
            choice::multi_allows_single(policy)
        } else {
            choice::is_choice(question_type)
        };
    let include_spelling = mixed
        && if multi {
            choice::multi_allows_spelling(policy)
        } else {
            !include_choice || !choice::is_strict(policy)
        };
    let mut result = service::candidates_for_sources(tx, access, context, None, true, None).await?;
    let mut configured = if mixed && (structured || include_choice) {
        let questions =
            service::candidates_for_sources(tx, access, context, question_type, true, policy)
                .await?;
        result.choice_preview = questions.choice_preview;
        result.choice_failures = questions.choice_failures;
        if structured {
            result.exclusions = questions.exclusions;
        }
        questions
            .candidates
            .into_iter()
            .filter(|c| structured || c.answer.choice.is_some())
            .map(|c| (c.unit_key.clone(), c))
            .collect::<BTreeMap<_, _>>()
    } else {
        BTreeMap::new()
    };
    let mut entries: Vec<_> = result
        .candidates
        .iter()
        .chain(configured.values())
        .filter_map(|c| c.entry_id)
        .collect();
    entries.sort_unstable();
    entries.dedup();
    let locale = if context.english_variant == "BrE" {
        FollowAlongLocale::EnGb
    } else {
        FollowAlongLocale::EnUs
    };
    let prompts = task_prompts(tx, &entries, locale).await?;
    let mut kinds = vec![Kind::FollowAlong];
    if mixed && multi {
        kinds.push(Kind::MultiSelect);
    }
    if include_choice {
        kinds.push(Kind::Choice);
    }
    if include_spelling {
        kinds.push(Kind::Spelling);
    }
    let slot = |base: Candidate, configured| {
        let spoken = base
            .entry_id
            .and_then(|id| prompts.get(&id))
            .filter(|prompt| {
                base.publication_id == Some(prompt.publication_id)
                    && base.form_ids.contains(&prompt.form_id)
            })
            .cloned();
        Slot {
            base,
            configured,
            spoken,
            legacy_spelling: !structured,
        }
    };
    let mut slots: Vec<_> = std::mem::take(&mut result.candidates)
        .into_iter()
        .map(|base| {
            let question = configured.remove(&base.unit_key);
            slot(base, question)
        })
        .collect();
    if structured {
        slots.extend(configured.into_values().map(|c| slot(c.clone(), Some(c))));
    }
    Ok((result, slots, kinds))
}
