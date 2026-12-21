//! Convert authorized lexical units into the selected mix without duplicating targets.
use super::*;
use crate::{
    follow_along::{
        dto::FollowAlongLocale,
        source::{TaskPrompt, task_prompts},
    },
    question_bank::learning as choice,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, HashMap, HashSet},
};

use super::{dto::PracticeQuestionType as Kind, readiness::TypeSupply};

impl Kind {
    fn existing(unit: &Unit) -> Self {
        let snapshot = &unit.question.answer_snapshot;
        [
            ("follow_along", Self::FollowAlong),
            ("translation", Self::Translation),
            ("multi_select", Self::MultiSelect),
            ("choice", Self::SingleChoice),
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
}

struct Slot {
    base: Candidate,
    configured: Option<Candidate>,
    extra_choice: Option<Candidate>,
    extra_spelling: Option<Candidate>,
    spoken: Option<TaskPrompt>,
    translation: Option<Candidate>,
    legacy_spelling: bool,
}

impl Slot {
    fn supports(&self, kind: Kind) -> bool {
        match kind {
            Kind::FollowAlong => self.spoken.is_some(),
            Kind::Translation => self.translation.is_some(),
            _ => {
                (kind == Kind::Spelling && (self.legacy_spelling || self.extra_spelling.is_some()))
                    || (kind == Kind::SingleChoice && self.extra_choice.is_some())
                    || self
                        .configured
                        .as_ref()
                        .is_some_and(|c| Kind::from_candidate(c) == kind)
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
            Kind::Translation => self
                .translation
                .take()
                .expect("selected a translation example"),
            Kind::Spelling if self.extra_spelling.is_some() => self
                .extra_spelling
                .take()
                .expect("selected alternate spelling"),
            Kind::Spelling if self.legacy_spelling => self.base,
            Kind::SingleChoice if self.extra_choice.is_some() => {
                self.extra_choice.take().expect("selected alternate choice")
            }
            _ => self
                .configured
                .take()
                .expect("selected a configured exercise"),
        }
    }
}

fn interleave(slots: Vec<Slot>, kinds: &[Kind]) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    if kinds == [Kind::Translation] {
        // With one kind, the only priority is a first question for each entry.
        let (mut first, repeats): (Vec<_>, Vec<_>) = slots
            .into_iter()
            .filter_map(|slot| slot.translation)
            .partition(|candidate| candidate.entry_id.is_none_or(|id| seen.insert(id)));
        first.extend(repeats);
        return first;
    }

    if kinds == [Kind::Spelling] {
        let (mut first, repeats): (Vec<_>, Vec<_>) = slots
            .into_iter()
            .filter(|slot| slot.supports(Kind::Spelling))
            .map(|slot| slot.take(Kind::Spelling))
            .partition(|candidate| candidate.entry_id.is_none_or(|id| seen.insert(id)));
        first.extend(repeats);
        return first;
    }

    interleave_remaining(slots, kinds, Vec::new())
}

fn interleave_remaining(
    slots: Vec<Slot>,
    kinds: &[Kind],
    mut chosen: Vec<Candidate>,
) -> Vec<Candidate> {
    let mut seen: HashSet<_> = chosen.iter().filter_map(|c| c.entry_id).collect();
    let mut followed: HashSet<_> = chosen
        .iter()
        .filter(|c| Kind::from_candidate(c) == Kind::FollowAlong)
        .map(|c| c.entry_id)
        .collect();
    chosen.reserve(slots.len());
    let mut lanes: Vec<BinaryHeap<_>> = (0..kinds.len()).map(|_| BinaryHeap::new()).collect();
    for (index, slot) in slots.iter().enumerate() {
        let alternatives = kinds.iter().filter(|&&kind| slot.supports(kind)).count();
        for (&kind, lane) in kinds.iter().zip(&mut lanes) {
            if slot.supports(kind) {
                lane.push(Reverse((false, alternatives, index)));
            }
        }
    }
    let mut slots: Vec<_> = slots.into_iter().map(Some).collect();
    loop {
        let before = chosen.len();
        for (&kind, lane) in kinds.iter().zip(&mut lanes) {
            while let Some(Reverse((seen_entry, alternatives, index))) = lane.pop() {
                let Some(slot) = slots[index].as_ref() else {
                    continue;
                };
                if kind == Kind::FollowAlong && followed.contains(&slot.base.entry_id) {
                    continue;
                }
                // A score can only get worse once. Refresh it lazily before choosing.
                if !seen_entry && slot.base.entry_id.is_some_and(|id| seen.contains(&id)) {
                    lane.push(Reverse((true, alternatives, index)));
                    continue;
                }
                let candidate = slots[index]
                    .take()
                    .expect("selected a candidate")
                    .take(kind);
                seen.extend(candidate.entry_id);
                if kind == Kind::FollowAlong {
                    followed.insert(candidate.entry_id);
                }
                chosen.push(candidate);
                break;
            }
        }
        if chosen.len() == before {
            break;
        }
    }
    chosen
}

// Reserve one distinct goal per possible type before filling the remaining slots.
// An augmenting step may move an earlier type away from another type's only slot.
fn reserve_kind_slots(edges: &[Vec<usize>], slots: usize) -> Vec<Option<usize>> {
    fn place(
        kind: usize,
        edges: &[Vec<usize>],
        owner: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> bool {
        for &slot in &edges[kind] {
            if std::mem::replace(&mut seen[slot], true) {
                continue;
            }
            if owner[slot].is_none_or(|earlier| place(earlier, edges, owner, seen)) {
                owner[slot] = Some(kind);
                return true;
            }
        }
        false
    }
    let mut owner = vec![None; slots];
    let mut order: Vec<_> = (0..edges.len()).collect();
    order.sort_by_key(|&kind| edges[kind].len());
    for kind in order {
        place(kind, edges, &mut owner, &mut vec![false; slots]);
    }
    let mut selected = vec![None; edges.len()];
    for (slot, kind) in owner.into_iter().enumerate() {
        if let Some(kind) = kind {
            selected[kind] = Some(slot);
        }
    }
    selected
}

pub(in crate::learning_tasks) async fn pool(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    question_type: Option<&str>,
    policy: Option<&str>,
    extra: ExtraQuestions,
) -> Result<CandidatePool, AppError> {
    let (mut result, slots, kinds) =
        available_slots(tx, access, context, question_type, policy, extra).await?;
    result.candidates = interleave(slots, &kinds);
    if result.choice_preview.is_some() {
        // A target assigned to follow-along is part of the plan's usable scope.
        service::strict_choice_preview(&mut result, access, context)?;
    }
    Ok(result)
}

pub(crate) async fn class_candidates(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    kinds: &[Kind],
) -> Result<Vec<Candidate>, AppError> {
    use crate::question_bank::list_choices;
    if kinds.is_empty() {
        return Ok(Vec::new());
    }
    let single = kinds.contains(&Kind::SingleChoice);
    let multi = kinds.contains(&Kind::MultiSelect);
    let spelling = kinds.contains(&Kind::Spelling);
    let (question_type, policy) = match (multi, single, spelling) {
        (true, true, true) => (
            Some(choice::MULTI_SELECT),
            Some(choice::MULTI_SINGLE_SPELLING_POLICY),
        ),
        (true, true, false) => (
            Some(choice::MULTI_SELECT),
            Some(choice::MULTI_SINGLE_POLICY),
        ),
        (true, false, true) => (Some(choice::MULTI_SELECT), Some(choice::MIXED_POLICY)),
        (true, false, false) => (Some(choice::MULTI_SELECT), Some(choice::STRICT_POLICY)),
        (false, true, _) => (Some(choice::CHOICE_EN_TO_ZH), Some(choice::STRICT_POLICY)),
        _ => (None, None),
    };
    let extra = ExtraQuestions {
        prepare_multiselect_review: false,
        follow_along: kinds
            .contains(&Kind::FollowAlong)
            .then_some(FollowAlongMode::MixedV1),
        translation: kinds
            .contains(&Kind::Translation)
            .then_some(TranslationMode::MixedV1),
    };
    let (_, mut slots, _) =
        available_slots(tx, access, context, question_type, policy, extra).await?;
    if multi && (single || spelling) {
        // Structured projection picks a preferred form per unit. For a class mix,
        // recover separately validated alternatives before assigning just one.
        let targets: HashSet<_> = slots
            .iter()
            .filter_map(|slot| {
                slot.configured
                    .as_ref()
                    .filter(|c| Kind::from_candidate(c) != Kind::Spelling)?
                    .target()
            })
            .collect();
        if single {
            let targets: HashSet<_> = slots
                .iter()
                .filter_map(|slot| {
                    slot.configured
                        .as_ref()
                        .filter(|c| Kind::from_candidate(c) == Kind::MultiSelect)?
                        .target()
                })
                .collect();
            if !targets.is_empty() {
                let sources = access.learning_sources(&context.english_variant)?;
                let mut singles: HashMap<_, _> = choice::build_pool(
                    tx,
                    &sources,
                    context,
                    true,
                    true,
                    Some(false),
                    Some(&targets),
                )
                .await?
                .candidates
                .into_iter()
                .map(|candidate| (candidate.unit_key.clone(), candidate))
                .collect();
                for slot in &mut slots {
                    slot.extra_choice = singles.remove(&slot.base.unit_key);
                }
            }
        }
        if spelling && !targets.is_empty() {
            let mut spellings: HashMap<_, _> = service::structured_candidates(
                tx,
                access,
                context,
                false,
                None,
                ExtraQuestions::default(),
                Some(&targets),
            )
            .await?
            .candidates
            .into_iter()
            .map(|candidate| (candidate.unit_key.clone(), candidate))
            .collect();
            for slot in &mut slots {
                slot.extra_spelling = spellings.remove(&slot.base.unit_key);
            }
        }
    }
    let mut candidates = if kinds.len() > 1 {
        let edges: Vec<Vec<_>> = kinds
            .iter()
            .map(|&kind| {
                slots
                    .iter()
                    .enumerate()
                    .filter_map(|(i, slot)| slot.supports(kind).then_some(i))
                    .collect()
            })
            .collect();
        let mut slots: Vec<_> = slots.into_iter().map(Some).collect();
        let reserved = reserve_kind_slots(&edges, slots.len())
            .into_iter()
            .zip(kinds)
            .filter_map(|(index, &kind)| {
                Some(
                    slots[index?]
                        .take()
                        .expect("reserved distinct slot")
                        .take(kind),
                )
            })
            .collect();
        interleave_remaining(slots.into_iter().flatten().collect(), kinds, reserved)
    } else {
        interleave(slots, kinds)
    };
    if candidates.iter().any(|c| list_choices::is_list(&c.answer)) {
        let sources = access.learning_sources(&context.english_variant)?;
        let mut pool = list_choices::Pool::for_sources(tx, &sources, context).await?;
        let mut frozen = Vec::with_capacity(candidates.len());
        for mut candidate in candidates {
            if !list_choices::is_list(&candidate.answer)
                || pool.freeze_assignment(tx, &mut candidate, context).await?
            {
                frozen.push(candidate);
            }
        }
        candidates = frozen;
    }
    Ok(candidates)
}

pub(super) async fn refresh_pool(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    question_type: Option<&str>,
    policy: Option<&str>,
    extra: ExtraQuestions,
    units: &[Unit],
) -> Result<CandidatePool, AppError> {
    let (mut result, slots, kinds) =
        available_slots(tx, access, context, question_type, policy, extra).await?;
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

pub(super) fn selected_types(
    question_type: Option<&str>,
    policy: Option<&str>,
    extra: ExtraQuestions,
) -> Vec<Kind> {
    let mixed = !matches!(extra.follow_along, Some(FollowAlongMode::OnlyV1))
        && extra.translation != Some(TranslationMode::OnlyV1);
    let multi = question_type == Some(choice::MULTI_SELECT);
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
    [
        (extra.follow_along.is_some(), Kind::FollowAlong),
        (extra.translation.is_some(), Kind::Translation),
        (mixed && multi, Kind::MultiSelect),
        (include_choice, Kind::SingleChoice),
        (include_spelling, Kind::Spelling),
    ]
    .into_iter()
    .filter_map(|(selected, kind)| selected.then_some(kind))
    .collect()
}

async fn available_slots(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    question_type: Option<&str>,
    policy: Option<&str>,
    extra: ExtraQuestions,
) -> Result<(CandidatePool, Vec<Slot>, Vec<Kind>), AppError> {
    let mixed = !matches!(extra.follow_along, Some(FollowAlongMode::OnlyV1))
        && extra.translation != Some(TranslationMode::OnlyV1);
    let kinds = selected_types(question_type, policy, extra);
    let structured = matches!(
        question_type,
        Some(choice::MULTI_SELECT | choice::FORM_SPELLING)
    );
    let include_choice = kinds.contains(&Kind::SingleChoice);
    let mut result = service::candidates_for_sources(
        tx,
        access,
        context,
        None,
        true,
        None,
        ExtraQuestions::default(),
    )
    .await?;
    let mut configured = if mixed && (structured || include_choice) {
        let questions = service::candidates_for_sources(
            tx,
            access,
            context,
            question_type,
            true,
            policy,
            extra,
        )
        .await?;
        result.choice_preview = questions.choice_preview;
        result.choice_failures = questions.choice_failures;
        if structured {
            result.exclusions = questions.exclusions;
            result.practice_supply.remove(&Kind::Spelling);
        }
        result.practice_supply.extend(
            questions
                .practice_supply
                .into_iter()
                .filter(|(kind, _)| structured || *kind != Kind::Spelling),
        );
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
    let prompts = if extra.follow_along.is_some() {
        task_prompts(tx, &entries, locale, &context.cefr_level).await?
    } else {
        Default::default()
    };
    let mut translations = if extra.translation.is_some() {
        translation::candidates(tx, access, context)
            .await?
            .into_iter()
            .map(|c| (c.unit_key.clone(), c))
            .collect::<BTreeMap<_, _>>()
    } else {
        BTreeMap::new()
    };
    let mut slot = |base: Candidate, configured| {
        let spoken = base
            .entry_id
            .and_then(|id| prompts.get(&id))
            .filter(|prompt| {
                base.publication_id == Some(prompt.publication_id)
                    && base.form_ids.contains(&prompt.form_id)
            })
            .cloned();
        Slot {
            translation: translations.remove(&base.unit_key),
            base,
            configured,
            extra_choice: None,
            extra_spelling: None,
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
    slots.extend(translations.into_values().map(|c| Slot {
        base: c.clone(),
        configured: None,
        extra_choice: None,
        extra_spelling: None,
        spoken: None,
        translation: Some(c),
        legacy_spelling: false,
    }));
    if extra.follow_along.is_some() {
        let word_count = slots
            .iter()
            .filter(|slot| slot.spoken.is_some())
            .filter_map(|slot| slot.base.entry_id)
            .collect::<HashSet<_>>()
            .len();
        result
            .practice_supply
            .insert(Kind::FollowAlong, TypeSupply::counted(word_count));
    }
    if extra.translation.is_some() {
        let count = slots
            .iter()
            .filter(|slot| slot.translation.is_some())
            .count();
        result
            .practice_supply
            .insert(Kind::Translation, TypeSupply::counted(count));
    }
    Ok((result, slots, kinds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_reserves_a_goal_for_the_only_spoken_slot() {
        let single_spoken_translation = [vec![0, 1, 2], vec![0], vec![1, 2]];
        assert_eq!(
            reserve_kind_slots(&single_spoken_translation, 3),
            [Some(1), Some(0), Some(2)]
        );
    }

    #[test]
    fn interleave_assigns_each_target_once_across_available_variants() {
        fn slot(name: &str) -> Slot {
            let id = Uuid::now_v7();
            let base = Candidate {
                alternatives: vec![],
                custom_item_id: None,
                source_wordlist_id: Uuid::nil(),
                source_revision: 1,
                source_membership_id: id,
                source_public_generation: None,
                entry_id: Some(id),
                entry_archive_generation: None,
                publication_id: None,
                pos_id: None,
                sense_id: None,
                definition_id: None,
                form_ids: Vec::new(),
                unit_key: name.into(),
                prompt: crate::learning_tasks::dto::LearningPrompt {
                    definition: "释义".into(),
                    part_of_speech: "noun".into(),
                },
                answer: serde_json::from_value(
                    serde_json::json!({"answers":[name],"keys":[name],"normalization_version":1}),
                )
                .unwrap(),
            };
            let mut multi = base.clone();
            multi.answer.multi_select = Some(
                crate::learning_tasks::question::structured::MultiSelectSnapshot {
                    list_scoped: false,
                    structure_id: id,
                    prompt: name.into(),
                    highlight_start: 0,
                    highlight_end: name.len(),
                    options: vec![],
                    evidence: None,
                },
            );
            Slot {
                base: base.clone(),
                configured: Some(multi),
                extra_choice: None,
                extra_spelling: Some(base),
                spoken: None,
                translation: None,
                legacy_spelling: false,
            }
        }
        let chosen = interleave(
            vec![slot("apple"), slot("orange")],
            &[Kind::MultiSelect, Kind::Spelling],
        );
        assert_eq!(
            chosen.iter().map(Kind::from_candidate).collect::<Vec<_>>(),
            [Kind::MultiSelect, Kind::Spelling]
        );
        assert_ne!(chosen[0].unit_key, chosen[1].unit_key);
    }
}
