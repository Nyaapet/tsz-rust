//! Convert authorized lexical units into the selected mix without duplicating targets.
use super::{dto::FollowAlongMode, *};
use crate::{
    follow_along::{
        dto::FollowAlongLocale,
        source::{TaskPrompt, task_prompts},
    },
    question_bank::learning as choice,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    FollowAlong,
    Choice,
    Spelling,
}

impl Kind {
    fn existing(unit: &Unit) -> Self {
        let snapshot = &unit.question.answer_snapshot;
        if snapshot
            .get("follow_along")
            .is_some_and(serde_json::Value::is_object)
        {
            Self::FollowAlong
        } else if snapshot
            .get("choice")
            .is_some_and(serde_json::Value::is_object)
        {
            Self::Choice
        } else {
            Self::Spelling
        }
    }
}

struct Slot {
    spelling: Candidate,
    choice: Option<Candidate>,
    spoken: Option<TaskPrompt>,
}

impl Slot {
    fn supports(&self, kind: Kind) -> bool {
        match kind {
            Kind::FollowAlong => self.spoken.is_some(),
            Kind::Choice => self.choice.is_some(),
            Kind::Spelling => true,
        }
    }

    fn take(mut self, kind: Kind) -> Candidate {
        match kind {
            Kind::FollowAlong => {
                self.spelling.answer.follow_along = self.spoken.take();
                self.spelling
            }
            Kind::Choice => self.choice.take().expect("selected a single-choice unit"),
            Kind::Spelling => self.spelling,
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
                                || !followed.contains(&slot.spelling.entry_id))
                    })
                })
                .min_by_key(|slot| {
                    let slot = slot.as_ref().expect("slot is available");
                    (
                        slot.spelling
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
        .map(|slot| (slot.spelling.unit_key.clone(), slot))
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
                followed.insert(slot.spelling.entry_id);
            }
            result.candidates.push(slot.take(previous));
        } else {
            fallback.push(slot);
        }
    }
    for slot in fallback {
        if let Some(kind) = kinds.iter().copied().find(|&kind| {
            slot.supports(kind)
                && (kind != Kind::FollowAlong || !followed.contains(&slot.spelling.entry_id))
        }) {
            if kind == Kind::FollowAlong {
                followed.insert(slot.spelling.entry_id);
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
    let include_choice =
        matches!(mode, FollowAlongMode::MixedV1) && choice::is_choice(question_type);
    let include_spelling =
        matches!(mode, FollowAlongMode::MixedV1) && (!include_choice || !choice::is_strict(policy));
    let mut result = service::candidates_for_sources(tx, access, context, None, true, None).await?;
    let mut choice_targets = if include_choice {
        let choices =
            service::candidates_for_sources(tx, access, context, question_type, true, policy)
                .await?;
        result.choice_preview = choices.choice_preview;
        choices
            .candidates
            .into_iter()
            .filter(|c| c.answer.choice.is_some())
            .map(|c| (c.unit_key.clone(), c))
            .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };
    let mut entries: Vec<_> = result
        .candidates
        .iter()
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
    if include_choice {
        kinds.push(Kind::Choice);
    }
    if include_spelling {
        kinds.push(Kind::Spelling);
    }
    let slots = std::mem::take(&mut result.candidates)
        .into_iter()
        .map(|spelling| {
            let spoken = spelling
                .entry_id
                .and_then(|id| prompts.get(&id))
                .filter(|prompt| {
                    spelling.publication_id == Some(prompt.publication_id)
                        && spelling.form_ids.contains(&prompt.form_id)
                })
                .cloned();
            let choice = choice_targets.remove(&spelling.unit_key);
            Slot {
                spelling,
                choice,
                spoken,
            }
        })
        .collect();
    Ok((result, slots, kinds))
}
