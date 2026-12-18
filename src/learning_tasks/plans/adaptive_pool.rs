//! Keep all allowed tasks for the same reading, with one progress record per word.
use super::*;
use crate::question_bank::learning as choice;
use dto::PracticeQuestionType as Kind;
use std::collections::{BTreeMap, HashSet};

pub(super) async fn prepare(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    input: &PreviewLearningPlan,
    extra: ExtraQuestions,
) -> Result<(CandidatePool, i64, LearningContext), AppError> {
    let (settings, access, count) = service::plan_sources(tx, auth, &input.wordlist_ids).await?;
    let selected = mixed_questions::selected_types(
        input.question_type.as_deref(),
        input.choice_policy.as_deref(),
        extra,
    );
    let mut by_sense = BTreeMap::<String, BTreeMap<Kind, Candidate>>::new();
    let mut order = Vec::new();
    let mut pool = CandidatePool {
        candidates: Vec::new(),
        choice_preview: None,
        practice_supply: Default::default(),
        choice_failures: Default::default(),
        exclusions: Default::default(),
    };
    for &kind in &selected {
        let candidates = match kind {
            Kind::Translation => translation::candidates(tx, &access, &settings).await?,
            Kind::FollowAlong => {
                mixed_questions::pool(
                    tx,
                    &access,
                    &settings,
                    None,
                    None,
                    ExtraQuestions {
                        follow_along: Some(FollowAlongMode::OnlyV1),
                        ..Default::default()
                    },
                )
                .await?
                .candidates
            }
            Kind::SingleChoice | Kind::MultiSelect | Kind::Spelling => {
                let (question_type, policy) = match kind {
                    Kind::SingleChoice => {
                        (Some(choice::CHOICE_EN_TO_ZH), Some(choice::STRICT_POLICY))
                    }
                    Kind::MultiSelect => (Some(choice::MULTI_SELECT), Some(choice::STRICT_POLICY)),
                    _ => (Some(choice::FORM_SPELLING), None),
                };
                let source = service::candidates_for_sources(
                    tx,
                    &access,
                    &settings,
                    question_type,
                    true,
                    policy,
                    extra,
                )
                .await?;
                pool.choice_failures.extend(source.choice_failures);
                pool.exclusions = source.exclusions;
                pool.practice_supply.extend(source.practice_supply);
                source.candidates
            }
        };
        for candidate in candidates {
            if Kind::from_candidate(&candidate) != kind {
                continue;
            }
            let key = candidate.unit_key.clone();
            if !by_sense.contains_key(&key) {
                order.push(key.clone());
            }
            by_sense.entry(key).or_default().insert(kind, candidate);
        }
    }
    if input.weak_from_run_id.is_none()
        && input.choice_policy.is_some()
        && !selected.contains(&Kind::Spelling)
    {
        pool.candidates = by_sense
            .values()
            .filter_map(|options| options.values().next().cloned())
            .collect();
        service::strict_choice_preview(&mut pool, &access, &settings)?;
        pool.candidates.clear();
    }
    // A second meaning cannot supply missing evidence about the first.
    if let Some(run) = input.weak_from_run_id {
        let cycle: Uuid = sqlx::query_scalar(
            "SELECT r.cycle_id FROM learning_runs r JOIN learning_tasks t ON t.id=r.task_id
             WHERE r.id=$1 AND r.user_id=$2 AND r.state='completed'
               AND r.practice_mode=$3 AND t.wordlist_ids=$4",
        )
        .bind(run)
        .bind(auth.subject)
        .bind(adaptive::MODE)
        .bind(&input.wordlist_ids)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("练习记录不存在"))?;
        let weak: HashSet<(String, Uuid)> = sqlx::query_as(
            "SELECT u.unit_key,u.source_membership_id FROM learning_cycle_units u
             WHERE u.cycle_id=$1 AND u.adaptive->>'result' IN ('weak','partial')
               AND (u.custom_item_id IS NULL OR EXISTS (
                   SELECT FROM wordlist_items i WHERE i.wordlist_id=u.source_wordlist_id
                    AND i.item_id=u.custom_item_id AND i.learning_membership_id=u.source_membership_id
                    AND i.custom_word=u.answer_snapshot->'custom_word'
               ))",
        )
        .bind(cycle)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .collect();
        order.retain(|key| {
            by_sense[key]
                .values()
                .any(|c| weak.contains(&(key.clone(), c.source_membership_id)))
        });
    }
    let mut words = BTreeMap::new();
    let mut word_order = Vec::new();
    for key in order {
        let choices = by_sense.remove(&key).expect("ordered sense");
        let sample = choices.values().next().expect("nonempty sense");
        let word = (sample.entry_id, sample.custom_item_id);
        if !words.contains_key(&word) {
            word_order.push(word);
        }
        let output =
            choices.contains_key(&Kind::Spelling) || choices.contains_key(&Kind::Translation);
        let meaning =
            choices.contains_key(&Kind::SingleChoice) || choices.contains_key(&Kind::MultiSelect);
        let priority = (output && meaning, output || meaning, choices.len());
        if words.get(&word).is_none_or(|(old, _)| priority > *old) {
            words.insert(word, (priority, choices));
        }
    }
    let mut usage = BTreeMap::<Kind, usize>::new();
    for word in word_order {
        let (_, choices) = words.remove(&word).expect("ordered word");
        let mut candidates: Vec<_> = choices.into_values().collect();
        candidates.sort_by_key(|c| {
            let kind = Kind::from_candidate(c);
            let priority = match kind {
                Kind::Spelling | Kind::Translation => 0,
                Kind::MultiSelect | Kind::SingleChoice => 1,
                Kind::FollowAlong => 2,
            };
            (priority, usage.get(&kind).copied().unwrap_or_default())
        });
        let mut first = candidates[0].clone();
        *usage.entry(Kind::from_candidate(&first)).or_default() += 1;
        if let Some(meaning) = candidates.iter().skip(1).find(|c| {
            matches!(
                Kind::from_candidate(c),
                Kind::SingleChoice | Kind::MultiSelect
            )
        }) {
            *usage.entry(Kind::from_candidate(meaning)).or_default() += 1;
        }
        first.alternatives = candidates;
        pool.candidates.push(first);
    }
    if pool.candidates.len() > 2000 {
        return Err(invalid("候选超过 2000 题，请拆分任务"));
    }
    Ok((pool, count, settings))
}
