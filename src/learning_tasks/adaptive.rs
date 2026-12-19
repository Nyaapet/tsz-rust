//! One finite practice run per wordlist. Only unfinished words enter the next pass.
use super::{
    plans::{self, dto::PracticeQuestionType as Kind},
    question::{AnswerSnapshot, Candidate},
    repository::*,
    service::answers::{AnswerContext, PracticeEvidence},
};
use crate::{
    error::{AppError, ErrorCode},
    learning_tasks::dto::LearningContext,
    platform::hash_json,
    question_bank::{learning, list_choices},
};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use sqlx::{Acquire, types::Json};
use uuid::Uuid;

pub(crate) const MODE: &str = "adaptive_v1";
pub(crate) fn capable(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|cap| cap.trim() == "adaptive-wordlist-v1")
        })
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct AdaptiveProgress {
    pub round: i16,
    pub round_size: i64,
    pub total: i64,
    pub remaining: i64,
    pub independent: i64,
    pub corrected: i64,
    pub partial: i64,
    pub weak: i64,
    pub insufficient: i64,
    pub spoken: i64,
}

pub(super) async fn progress(
    tx: &mut Tx<'_>,
    run: &RunRow,
) -> Result<Option<AdaptiveProgress>, AppError> {
    if run.practice_mode.as_deref() != Some(MODE) {
        return Ok(None);
    }
    sqlx::query_as(
        "WITH latest AS (
        SELECT adaptive_round AS round,count(*) AS size FROM learning_questions
        WHERE run_id=$1 GROUP BY adaptive_round ORDER BY adaptive_round DESC LIMIT 1
    ) SELECT (SELECT round FROM latest) AS round,(SELECT size FROM latest) AS round_size,
        count(*) AS total, count(*) FILTER(WHERE covered_answer_id IS NULL) AS remaining,
        count(*) FILTER(WHERE adaptive->>'result'='independent') AS independent,
        count(*) FILTER(WHERE adaptive->>'result'='corrected') AS corrected,
        count(*) FILTER(WHERE adaptive->>'result'='partial') AS partial,
        count(*) FILTER(WHERE adaptive->>'result'='weak') AS weak,
        count(*) FILTER(WHERE adaptive->>'result'='insufficient') AS insufficient,
        count(*) FILTER(WHERE adaptive->>'result'='spoken') AS spoken
        FROM learning_cycle_units WHERE cycle_id=$2",
    )
    .bind(run.id)
    .bind(run.cycle_id)
    .fetch_one(&mut **tx)
    .await
    .map(Some)
    .map_err(AppError::internal)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResultKind {
    Independent,
    Corrected,
    Partial,
    Weak,
    Insufficient,
    Spoken,
}

#[derive(Debug, Serialize, Deserialize)]
struct Attempt {
    kind: Kind,
    passed: bool,
    limited: bool,
    // Opaque option IDs and order cannot turn a repeated choice into new evidence.
    material: Option<Vec<u8>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Track {
    materials: Vec<Candidate>,
    attempts: Vec<Attempt>,
    next: Option<Kind>,
    result: Option<ResultKind>,
}

fn recognition(kind: Kind) -> bool {
    matches!(kind, Kind::SingleChoice | Kind::MultiSelect)
}

pub(super) fn material(answer: &AnswerSnapshot) -> Result<Option<Vec<u8>>, AppError> {
    if let Some(example) = &answer.translation {
        return hash_json(&example.sentence_id).map(Some);
    }
    let (prompt, mut options): (&str, Vec<_>) = if let Some(multi) = &answer.multi_select {
        (
            &multi.prompt,
            multi.options.iter().map(|o| &o.definition).collect(),
        )
    } else if let Some(choice) = &answer.choice {
        (
            choice
                .usage
                .as_ref()
                .map_or(&choice.content.target.spelling, |u| &u.text),
            choice
                .content
                .options
                .iter()
                .map(|o| &o.candidate.definition)
                .collect(),
        )
    } else {
        // Pure spelling can test unaided production twice without disclosing the answer.
        return Ok(None);
    };
    options.sort();
    hash_json(&(prompt, options)).map(Some)
}

impl Track {
    pub(super) fn new(c: &Candidate) -> Self {
        Self {
            materials: c.alternatives.clone(),
            attempts: Vec::new(),
            next: None,
            result: None,
        }
    }

    fn observe(
        &mut self,
        answer: &AnswerSnapshot,
        practice: &PracticeEvidence,
        correct: bool,
        hint: bool,
    ) -> Result<(), AppError> {
        let kind = Kind::from_answer(answer);
        let key = material(answer)?;
        let repeated = key.is_some() && self.attempts.iter().any(|a| a.material == key);
        let limited = repeated || matches!(practice, PracticeEvidence::TranslationDeferred);
        let passed = correct
            && !hint
            && !limited
            && matches!(
                practice,
                PracticeEvidence::Standard
                    | PracticeEvidence::TranslationIndependent
                    | PracticeEvidence::Speech
            );
        self.attempts.push(Attempt {
            kind,
            passed,
            limited,
            material: key,
        });
        let kinds: Vec<_> = self.materials.iter().map(Kind::from_candidate).collect();
        let (next, result) = decide(&kinds, &self.attempts);
        self.next = next;
        self.result = result;
        if next.is_none() {
            self.materials.clear();
        }
        Ok(())
    }

    fn next_candidate(&self) -> Result<Candidate, AppError> {
        let kind = self.next.ok_or_else(unavailable)?;
        let mut c = self
            .materials
            .iter()
            .find(|c| Kind::from_candidate(c) == kind)
            .cloned()
            .ok_or_else(unavailable)?;
        let previous = self.attempts.iter().filter(|a| a.kind == kind).count();
        if previous > 0 {
            if let Some(example) = c.answer.translation_variants.get(previous - 1).cloned() {
                c.prompt.definition.clone_from(&example.clues[0].text);
                c.prompt.part_of_speech.clone_from(&example.part_of_speech);
                c.answer.translation = Some(example);
            }
            if let Some(multi) = c.answer.multi_select_variants.get(previous - 1).cloned() {
                c.answer.multi_select = Some(multi);
            }
        }
        Ok(c)
    }
}

// A missed requirement gets one more chance. Production and recognition
// cannot substitute for each other, even when a learner gets three answers right.
fn decide(kinds: &[Kind], attempts: &[Attempt]) -> (Option<Kind>, Option<ResultKind>) {
    let speech = kinds.contains(&Kind::FollowAlong);
    let output = kinds
        .iter()
        .copied()
        .find(|k| matches!(k, Kind::Spelling | Kind::Translation));
    let meaning = kinds.iter().copied().find(|k| recognition(*k));
    let n = attempts.len();
    let core: Vec<_> = attempts
        .iter()
        .filter(|a| a.kind != Kind::FollowAlong)
        .collect();
    let passed = core.iter().filter(|a| a.passed).count();
    let schedule = |k| (Some(k), None);
    let finish = |result| (None, Some(result));
    if core.is_empty() {
        return if n < 2 {
            schedule(Kind::FollowAlong)
        } else if attempts.iter().any(|a| a.passed) {
            finish(ResultKind::Spoken)
        } else {
            finish(ResultKind::Insufficient)
        };
    }
    let only_choice = output.is_none();
    let required = if only_choice { 3 } else { 2 };
    if n == 1 {
        let alternate = kinds
            .iter()
            .copied()
            .find(|k| *k != Kind::FollowAlong && *k != core[0].kind);
        return schedule(if only_choice {
            alternate.unwrap_or(core[0].kind)
        } else {
            meaning.or(alternate).unwrap_or(core[0].kind)
        });
    }
    if only_choice && (n == 2 || (n == 3 && passed == 2)) {
        let kind = kinds
            .iter()
            .copied()
            .find(|k| recognition(*k) && *k != core[n - 1].kind);
        return schedule(kind.unwrap_or(core[0].kind));
    }
    if !only_choice && n < 4 {
        let missing: Vec<_> = core[..2].iter().filter(|a| !a.passed).collect();
        if let Some(retry) = missing.get(n - 2) {
            return schedule(retry.kind);
        }
    }
    if speech && n < 4 && n == core.len() {
        return schedule(Kind::FollowAlong);
    }
    let result = if passed >= required {
        if core.len() == required {
            ResultKind::Independent
        } else {
            ResultKind::Corrected
        }
    } else if core.iter().any(|a| a.limited) {
        ResultKind::Insufficient
    } else if passed >= required - 1 {
        ResultKind::Partial
    } else {
        ResultKind::Weak
    };
    finish(result)
}

pub(super) async fn vary_choice(
    tx: &mut Tx<'_>,
    pool: &mut Option<crate::question_bank::algorithm::Pool>,
    settings: &LearningContext,
    history: &[Vec<u8>],
    answer: &mut AnswerSnapshot,
) -> Result<(), AppError> {
    let Some(choice) = answer.choice.as_mut() else {
        return Ok(());
    };
    if pool.is_none() {
        *pool = Some(
            crate::question_bank::algorithm::Pool::load(
                tx,
                &settings.cefr_level,
                &settings.english_variant,
            )
            .await?,
        );
    }
    let pool = pool.as_mut().expect("initialized question bank");
    // Refresh even on retries: a preview distractor may have been withdrawn.
    // If this is the only valid set, observe() marks repeated evidence as limited.
    choice.content = pool
        .content(tx, &choice.content.target, &settings.cefr_level, true, true)
        .await?
        .ok_or_else(unavailable)?;
    choice
        .supplemental_entries
        .clone_from(&pool.supplemental_entries);
    if history.is_empty() {
        return Ok(());
    }
    let target = &choice.content.target;
    for option in &choice.content.options {
        let id = option.candidate.source.entry_id;
        if id == target.source.entry_id {
            continue;
        }
        if let Some(fresh) = pool
            .content_avoiding(tx, target, &settings.cefr_level, true, true, Some(id))
            .await?
        {
            let mut definitions: Vec<_> = fresh
                .options
                .iter()
                .map(|o| &o.candidate.definition)
                .collect();
            definitions.sort();
            let digest = hash_json(&(&target.spelling, definitions))?;
            if !history.contains(&digest) {
                choice.content = fresh;
                choice
                    .supplemental_entries
                    .clone_from(&pool.supplemental_entries);
                break;
            }
        }
    }
    Ok(())
}

/// Retire a broken run and its key together, preserving questions and answers.
pub(super) async fn retire_run(tx: &mut Tx<'_>, task: Uuid) -> Result<bool, AppError> {
    let affected = sqlx::query(
        "UPDATE learning_runs SET state='invalidated' WHERE task_id=$1 AND practice_mode=$2
         AND state IN ('active','invalidated')",
    )
    .bind(task)
    .bind(MODE)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if affected.rows_affected() == 0 {
        return Ok(false);
    }
    plans::cancel_cycles(tx, task).await?;
    sqlx::query("UPDATE learning_tasks SET state='archived',revision=revision+1 WHERE id=$1 AND state='active'")
        .bind(task)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(true)
}

/// None means the current answer stands but the run cannot be completed.
pub(super) async fn record(
    tx: &mut Tx<'_>,
    context: &AnswerContext<'_>,
    answer_id: Uuid,
    practice: &PracticeEvidence,
    correct: bool,
) -> Result<Option<i32>, AppError> {
    let q = context.q;
    let row = context.row;
    let unit = q.cycle_unit_id.ok_or_else(unavailable)?;
    let Json(mut track) = sqlx::query_scalar::<_,Json<Track>>(
        "SELECT adaptive FROM learning_cycle_units WHERE id=$1 AND covered_answer_id IS NULL FOR UPDATE"
    )
    .bind(unit)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(unavailable)?;
    let snapshot = serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
    track.observe(&snapshot, practice, correct, q.spelling_hint_seen)?;
    sqlx::query("UPDATE learning_cycle_units SET adaptive=$2 WHERE id=$1")
        .bind(unit)
        .bind(Json(&track))
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    if track.result.is_some() {
        plans::cover(tx, Some(unit), answer_id).await?;
    }
    if context.ans.len() + 1 != row.target_count as usize {
        return Ok(Some(row.target_count));
    }
    // A withdrawn option can invalidate the next pass. Roll back just
    // materialization in that case. Database and other errors still propagate.
    let mut next = tx.begin().await.map_err(AppError::internal)?;
    match append_round(&mut next, context).await {
        Ok(count) => {
            next.commit().await.map_err(AppError::internal)?;
            Ok(Some(count))
        }
        Err(error)
            if matches!(
                error.code(),
                ErrorCode::LearningRunUnavailable | ErrorCode::LearningTaskConflict
            ) =>
        {
            next.rollback().await.map_err(AppError::internal)?;
            retire_run(tx, row.task_id).await?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

async fn append_round(tx: &mut Tx<'_>, context: &AnswerContext<'_>) -> Result<i32, AppError> {
    let row = context.row;
    let mut pending:Vec<(Uuid,Json<Track>)> = sqlx::query_as(
        "SELECT id,adaptive FROM learning_cycle_units WHERE cycle_id=$1 AND covered_answer_id IS NULL ORDER BY position"
    )
    .bind(row.cycle_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if pending.is_empty() {
        // Release the active direct-practice key without exposing this plan in the manual task list.
        sqlx::query("UPDATE learning_tasks SET state='archived', revision=revision+1 WHERE id=$1")
            .bind(row.task_id)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        return Ok(row.target_count);
    }
    if !context.access.grace.is_empty() {
        return Err(unavailable());
    }
    let previous: std::collections::HashMap<_, _> = context
        .qs
        .iter()
        .filter_map(|q| q.cycle_unit_id.map(|unit| (unit, q)))
        .collect();
    pending.shuffle(&mut rand::rng());
    // Reserve the first five slots for words seen furthest back when the list permits it.
    for i in 0..pending.len().min(5) {
        let separation = |unit: &Uuid| row.target_count + i as i32 - previous[unit].position - 1;
        if separation(&pending[i].0) >= 5 {
            continue;
        }
        if let Some(j) = (i + 1..pending.len()).max_by_key(|&j| separation(&pending[j].0))
            && separation(&pending[j].0) > separation(&pending[i].0)
        {
            pending.swap(i, j);
        }
    }
    let settings: LearningContext =
        serde_json::from_value(row.settings_snapshot.clone()).map_err(AppError::internal)?;
    let mut redraw = None;
    let mut turns = Vec::with_capacity(pending.len());
    for (unit, Json(track)) in pending {
        let mut c = track.next_candidate()?;
        if !list_choices::is_list(&c.answer) {
            let history = track
                .attempts
                .iter()
                .filter(|a| a.kind == Kind::SingleChoice)
                .filter_map(|a| a.material.clone())
                .collect::<Vec<_>>();
            vary_choice(tx, &mut redraw, &settings, &history, &mut c.answer).await?;
            if let Some(choice) = &mut c.answer.choice {
                learning::freeze_options(choice);
                learning::shuffle_answer(&mut c.answer, None);
            }
            if let Some(multi) = &mut c.answer.multi_select {
                multi.shuffle();
            }
        }
        let fingerprint = hash_json(&c)?;
        turns.push((
            unit,
            previous[&unit].id,
            (track.attempts.len() + 1) as i16,
            c,
            fingerprint,
        ));
    }
    let choices: Vec<_> = turns
        .iter()
        .filter(|(_, _, _, c, _)| !list_choices::is_list(&c.answer))
        .filter_map(|(_, _, _, c, _)| c.answer.choice.as_ref().map(|choice| &choice.content))
        .collect();
    if !choices.is_empty() {
        crate::question_bank::source::validate_batch(tx, &choices, &settings.english_variant)
            .await?;
    }
    let target = row.target_count + turns.len() as i32;
    for (batch, chunk) in turns.chunks(100).enumerate() {
        let mut query = sqlx::QueryBuilder::new(
            "INSERT INTO learning_questions (id,run_id,cycle_id,cycle_unit_id,position,source_wordlist_id,source_revision,
            source_membership_id,source_public_generation,entry_id,entry_archive_generation,publication_id,pos_id,sense_id,
            definition_id,form_ids,unit_key,prompt_snapshot,answer_snapshot,fingerprint,custom_item_id,practice_kind,retry_of,adaptive_round) "
        );
        query.push_values(
            chunk.iter().enumerate(),
            |mut values, (index, (unit, parent, round, c, fingerprint))| {
                values
                    .push_bind(Uuid::now_v7())
                    .push_bind(row.id)
                    .push_bind(row.cycle_id)
                    .push_bind(unit)
                    .push_bind(row.target_count + (100 * batch + index) as i32)
                    .push_bind(c.source_wordlist_id)
                    .push_bind(c.source_revision)
                    .push_bind(c.source_membership_id)
                    .push_bind(c.source_public_generation)
                    .push_bind(c.entry_id)
                    .push_bind(c.entry_archive_generation)
                    .push_bind(c.publication_id)
                    .push_bind(c.pos_id)
                    .push_bind(c.sense_id)
                    .push_bind(c.definition_id)
                    .push_bind(&c.form_ids)
                    .push_bind(&c.unit_key)
                    .push_bind(Json(&c.prompt))
                    .push_bind(Json(&c.answer))
                    .push_bind(fingerprint)
                    .push_bind(c.custom_item_id)
                    .push_bind("retry")
                    .push_bind(parent)
                    .push_bind(round);
            },
        );
        query
            .build()
            .persistent(chunk.len() == 100)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    list_choices::refresh_run(
        tx,
        row.id,
        &row.settings_snapshot,
        false,
        context.ranking_enabled,
    )
    .await?;
    let all = questions(tx, row.id).await?;
    let added = &all[context.qs.len()..];
    let refs: Vec<_> = added.iter().collect();
    let access = sources_for_units(tx, context.auth, context.lists, &refs).await?;
    if added.iter().any(|q| !access.can_practice(q)) {
        return Err(unavailable());
    }
    sqlx::query("UPDATE learning_runs SET target_count=$2 WHERE id=$1")
        .bind(row.id)
        .bind(target)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    fn simulate(kinds: &[Kind], grades: &[bool]) -> (Vec<Kind>, ResultKind) {
        let mut attempts = Vec::new();
        let mut next = kinds[0];
        for &passed in grades {
            attempts.push(Attempt {
                kind: next,
                passed,
                limited: false,
                material: None,
            });
            let (pending, status) = decide(kinds, &attempts);
            if let Some(status) = status {
                return (attempts.iter().map(|a| a.kind).collect(), status);
            }
            next = pending.expect("unfinished word needs an exercise");
        }
        panic!("unexpected fifth attempt");
    }

    #[test]
    fn independent_production_and_recognition_cannot_replace_each_other() {
        let kinds = &[Spelling, SingleChoice, FollowAlong];
        assert_eq!(
            simulate(kinds, &[true, true, false]),
            (
                vec![Spelling, SingleChoice, FollowAlong],
                ResultKind::Independent
            )
        );
        assert_eq!(
            simulate(kinds, &[false, true, false, true]),
            (
                vec![Spelling, SingleChoice, Spelling, FollowAlong],
                ResultKind::Partial
            )
        );
        assert_eq!(
            simulate(kinds, &[false, false, true, true]),
            (
                vec![Spelling, SingleChoice, Spelling, SingleChoice],
                ResultKind::Corrected
            )
        );
        assert_eq!(
            simulate(&[Translation, MultiSelect], &[true, false, true]),
            (
                vec![Translation, MultiSelect, MultiSelect],
                ResultKind::Corrected
            )
        );
    }

    #[test]
    fn three_distinct_choice_successes_are_needed_and_a_single_hit_is_weak() {
        for correct in 0u8..16 {
            let grades = [1, 2, 4, 8].map(|bit| correct & bit != 0);
            let (asked, result) = simulate(&[SingleChoice], &grades);
            let count = grades[..3].iter().filter(|&&g| g).count();
            assert_eq!(asked.len(), if count == 2 { 4 } else { 3 });
            let expected = match (count, grades[3]) {
                (3, _) => ResultKind::Independent,
                (2, true) => ResultKind::Corrected,
                (2, false) => ResultKind::Partial,
                _ => ResultKind::Weak,
            };
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn all_thirty_one_selections_terminate_in_two_to_four_turns() {
        for mask in 1..32 {
            let available: Vec<_> = [
                Spelling,
                Translation,
                MultiSelect,
                SingleChoice,
                FollowAlong,
            ]
            .into_iter()
            .enumerate()
            .filter_map(|(i, k)| ((mask & (1 << i)) != 0).then_some(k))
            .collect();
            for grades in 0..16 {
                let (asked, _) = simulate(&available, &[1, 2, 4, 8].map(|bit| grades & bit != 0));
                assert!((2..=4).contains(&asked.len()));
                assert!(asked.iter().all(|k| available.contains(k)));
                if available.len() > 1 {
                    assert!(!asked[..asked.len() - 1].contains(&FollowAlong));
                }
            }
        }
    }
}
