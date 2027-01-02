//! Answer replay and submission; progress, retries, rewards and final source checks commit atomically.
use super::match_hash;
use crate::{
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    learning_tasks::{dto::*, mastery, plans, question::*, repository::*, rewards},
    platform::hash_json as hash,
};
use sqlx::PgPool;
use std::collections::HashMap;
use uuid::Uuid;

async fn answer_receipt(
    tx: &mut Tx<'_>,
    run_id: Uuid,
    key: Uuid,
    h: &[u8],
) -> Result<Option<Uuid>, AppError> {
    let row: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id,request_hash FROM learning_answers WHERE run_id=$1 AND request_key=$2",
    )
    .bind(run_id)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if let Some((id, old)) = row {
        match_hash(&old, h)?;
        Ok(Some(id))
    } else {
        Ok(None)
    }
}

async fn receipt_view(
    pool: &PgPool,
    auth: &AuthUser,
    run_id: Uuid,
    answer_id: Uuid,
    cache: Option<&BoardFingerprints>,
) -> Result<LearningAnswerReceipt, AppError> {
    let task_id = run_task(pool, auth, run_id).await?;
    let lists = task_lists(pool, auth, task_id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    task(&mut tx, auth, task_id).await?;
    let row = run(&mut tx, auth, run_id).await?;
    let qs = questions(&mut tx, run_id).await?;
    let access = progress_sources(&mut tx, auth, &lists, &row, &qs, cache).await?;
    let ans = answers(&mut tx, run_id).await?;
    let a = ans
        .values()
        .find(|a| a.id == answer_id)
        .ok_or_else(|| AppError::not_found("作答不存在"))?;
    let q = qs
        .iter()
        .find(|q| q.id == a.question_id)
        .ok_or_else(|| AppError::not_found("题目不存在"))?;
    let mut result = LearningAnswerReceipt {
        answer_id: a.id,
        question_id: q.id,
        is_correct: a.is_correct,
        accepted_at: a.accepted_at,
        phase_completed: false,
        phase_summary: None,
        next_phase: None,
        run: run_view(&mut tx, &row, &qs, &access).await?,
        question: question_view(q, Some(a), &access, &row.question_type)?,
    };
    if row.practice_mode.as_deref() == Some(super::super::skills::MODE) {
        let answered_phase = q.phase_index.and_then(|index| {
            result
                .run
                .phases
                .iter()
                .find(|phase| phase.phase_index == index)
        });
        result.phase_completed = answered_phase.is_some_and(|phase| {
            matches!(
                phase.state,
                LearningPhaseState::AwaitingSummary | LearningPhaseState::Completed
            ) && phase.summary.is_some()
        });
        result.phase_summary = answered_phase.and_then(|phase| phase.summary.clone());
        result.next_phase = q.phase_index.and_then(|index| {
            result
                .run
                .phases
                .iter()
                .find(|phase| {
                    phase.phase_index > index
                        && matches!(
                            phase.state,
                            LearningPhaseState::Pending | LearningPhaseState::Active
                        )
                })
                .cloned()
        });
    }
    if row.practice_mode.as_deref() == Some(super::super::skills::MODE) {
        super::super::skills::groups(&mut tx, &row, std::slice::from_mut(&mut result.question))
            .await?;
    }
    crate::learning_tasks::presentation::populate(
        &mut tx,
        std::iter::once(q),
        std::slice::from_mut(&mut result.question),
    )
    .await?;
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}

pub async fn answer(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: SubmitLearningAnswer,
    invitation_rewards_enabled: bool,
    memory_enabled: bool,
    ranking_enabled: bool,
) -> Result<LearningAnswerReceipt, AppError> {
    answer_with_cache(
        pool,
        auth,
        id,
        input,
        (invitation_rewards_enabled, memory_enabled, ranking_enabled),
        None,
    )
    .await
}

pub(in crate::learning_tasks) async fn answer_with_cache(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    mut input: SubmitLearningAnswer,
    (invitation_rewards_enabled, memory_enabled, ranking_enabled): (bool, bool, bool),
    cache: Option<&BoardFingerprints>,
) -> Result<LearningAnswerReceipt, AppError> {
    let (request_key, question_id) = input.canonicalize()?;
    let h = hash(&input)?;
    let scope = run_scope(pool, auth, id).await?;
    let lists = scope
        .as_ref()
        .map_or(&[][..], |(_, lists)| lists.as_slice());
    let mut tx = begin(pool, auth, lists).await?;
    let (task_id, lists) = scope.ok_or_else(|| AppError::not_found("轮次不存在"))?;
    // The learner lock serializes every answer for this owner. Check the
    // receipt before task visibility, including after a source withdrawal.
    if let Some(a) = answer_receipt(&mut tx, id, request_key, &h).await? {
        tx.commit().await.map_err(AppError::internal)?;
        return receipt_view(pool, auth, id, a, cache).await;
    }
    let t = task(&mut tx, auth, task_id).await?;
    let row = run(&mut tx, auth, id).await?;
    let qs = questions(&mut tx, id).await?;
    let q = qs
        .iter()
        .find(|q| q.id == question_id)
        .ok_or_else(|| AppError::not_found("题目不存在"))?;
    let ans = answers(&mut tx, id).await?;
    if row.practice_mode.as_deref() == Some(super::super::skills::MODE) {
        if row.phase_state != "active" {
            return Err(conflict("请先查看本轮总结，再进入下一轮"));
        }
        if q.phase_index != Some(row.active_phase_index) {
            return Err(conflict("请按阶段顺序完成当前题目"));
        }
    }
    if ans.contains_key(&q.id) {
        return Err(AppError::conflict(
            ErrorCode::LearningAlreadyAnswered,
            None,
            "该题已记录首次作答，请恢复服务器进度",
        ));
    }
    let snapshot: AnswerSnapshot =
        serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
    if snapshot.translation.is_some() {
        return Err(invalid("请通过翻译题提交作答"));
    }
    if row.practice_mode.is_some()
        && qs
            .iter()
            .filter(|q| {
                row.practice_mode.as_deref() != Some(super::super::skills::MODE)
                    || q.phase_index == Some(row.active_phase_index)
            })
            .find(|q| !ans.contains_key(&q.id))
            .is_none_or(|next| next.id != q.id)
    {
        return Err(conflict("请按顺序完成当前题目后继续重练"));
    }
    let access = progress_sources(&mut tx, auth, &lists, &row, &qs, cache).await?;
    let view = run_view(&mut tx, &row, &qs, &access).await?;
    let choice_task = crate::question_bank::learning::is_choice(Some(&row.question_type));
    if view.state != LearningRunState::Active
        || t.state != LearningTaskState::Active
        || !access.can_practice(q)
        || row.grading_version
            != if row.generation_version == WORDLIST_GENERATION_VERSION && choice_task {
                WORDLIST_GRADING_VERSION
            } else if choice_task {
                crate::question_bank::learning::GRADING
            } else {
                GRADING_VERSION
            }
    {
        if view.state != row.state {
            sqlx::query("UPDATE learning_runs SET state=$2 WHERE id=$1")
                .bind(id)
                .bind(view.state)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            tx.commit().await.map_err(AppError::internal)?;
        }
        return Err(unavailable());
    }
    let spoken = snapshot.follow_along.is_some();
    let grading_version = if spoken {
        crate::learning_tasks::follow_along::GRADING_VERSION
    } else if snapshot.multi_select.is_some() {
        mastery::SET_GRADING
    } else if snapshot.choice.is_some() || !snapshot.custom_options.is_empty() {
        crate::question_bank::learning::GRADING
    } else {
        GRADING_VERSION
    };
    let (submitted, normalized, correct) = if let Some(prompt) = &snapshot.follow_along {
        if qs
            .iter()
            .find(|q| !ans.contains_key(&q.id) && access.can_practice(q))
            .is_none_or(|next| next.id != q.id)
        {
            return Err(conflict("请先完成当前跟读题"));
        }
        let SubmitLearningAnswer::Text {
            answer,
            follow_along_attempt_id,
            ..
        } = &input
        else {
            return Err(invalid("答案格式与本题题型不符"));
        };
        let outcome = crate::learning_tasks::follow_along::grade(
            &mut tx,
            q,
            prompt,
            answer,
            *follow_along_attempt_id,
        )
        .await?;
        sqlx::query("UPDATE follow_along_attempts SET canceled=true,audio_digest=NULL WHERE question_id=$1 AND lease_id IS NOT NULL")
            .bind(q.id).execute(&mut *tx).await.map_err(AppError::internal)?;
        (
            outcome.as_str().to_owned(),
            outcome.as_str().to_owned(),
            outcome == LearningFollowAlongOutcome::Confirmed,
        )
    } else {
        match (&input, &snapshot.multi_select) {
            (
                SubmitLearningAnswer::Text {
                    follow_along_attempt_id: Some(_),
                    ..
                },
                _,
            ) => {
                return Err(conflict("该题不接受跟读评测"));
            }
            (SubmitLearningAnswer::Text { answer, .. }, _)
                if row.practice_mode.is_some() && answer == mastery::UNKNOWN =>
            {
                (answer.clone(), answer.clone(), false)
            }
            (
                SubmitLearningAnswer::Selection {
                    selected_option_ids,
                    ..
                },
                Some(multi),
            ) => {
                let correct = multi.grade(selected_option_ids)?;
                let value =
                    serde_json::to_string(selected_option_ids).map_err(AppError::internal)?;
                (value.clone(), value, correct)
            }
            (SubmitLearningAnswer::Text { answer, .. }, None) => {
                let (normalized, correct) = if !snapshot.custom_options.is_empty() {
                    super::super::skills::custom::grade(&snapshot, q, answer)?
                } else if snapshot.choice.is_some() {
                    crate::question_bank::learning::grade(&snapshot, answer)?
                } else {
                    grade_spelling(&snapshot, answer)?
                };
                (answer.clone(), normalized, correct)
            }
            _ => return Err(invalid("答案格式与本题题型不符")),
        }
    };
    let context = AnswerContext {
        auth,
        row: &row,
        qs: &qs,
        q,
        ans: &ans,
        access: &access,
        lists: &lists,
        invitation_rewards_enabled,
        memory_enabled,
        ranking_enabled,
    };
    let result = GradedAnswer {
        submitted,
        normalized,
        correct,
        grading_version,
        practice: if spoken {
            PracticeEvidence::Speech
        } else {
            PracticeEvidence::Standard
        },
    };
    let answer_id = record(&mut tx, context, result, request_key, h, cache).await?;
    tx.commit().await.map_err(AppError::internal)?;
    receipt_view(pool, auth, id, answer_id, cache).await
}

pub(in crate::learning_tasks) struct AnswerContext<'a> {
    pub auth: &'a AuthUser,
    pub row: &'a RunRow,
    pub qs: &'a [QuestionRow],
    pub q: &'a QuestionRow,
    pub ans: &'a HashMap<Uuid, AnswerRow>,
    pub access: &'a SourceAccess,
    pub lists: &'a [Uuid],
    pub invitation_rewards_enabled: bool,
    pub memory_enabled: bool,
    pub ranking_enabled: bool,
}

pub(in crate::learning_tasks) struct GradedAnswer {
    pub submitted: String,
    pub normalized: String,
    pub correct: bool,
    pub grading_version: &'static str,
    pub practice: PracticeEvidence,
}

#[derive(PartialEq, Eq)]
pub(in crate::learning_tasks) enum PracticeEvidence {
    Standard,
    Speech,
    TranslationIndependent,
    TranslationMistake,
    TranslationAssisted,
    TranslationDeferred,
}

async fn finish_skill_phase(
    tx: &mut Tx<'_>,
    row: &RunRow,
    question: &QuestionRow,
) -> Result<bool, AppError> {
    let Some(phase_id) = question.phase_id else {
        return Ok(false);
    };
    let Some((question_count, answered_count, correct_count)): Option<(i32, i64, i64)> =
        sqlx::query_as(
            "SELECT p.question_count,count(a.id),count(a.id) FILTER(WHERE a.is_correct)
             FROM learning_run_phases p
             LEFT JOIN learning_questions q ON q.phase_id=p.id
             LEFT JOIN learning_answers a ON a.question_id=q.id
             WHERE p.id=$1 AND p.run_id=$2
             GROUP BY p.id,p.question_count",
        )
        .bind(phase_id)
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
    else {
        return Ok(false);
    };
    if answered_count < i64::from(question_count) {
        return Ok(false);
    }
    let accuracy = if question_count == 0 {
        0.0
    } else {
        correct_count as f64 / f64::from(question_count)
    };
    let summary = serde_json::json!({
        "total_count": question_count,
        "answered_count": answered_count,
        "correct_count": correct_count,
        "skipped_count": 0,
        "accuracy": accuracy,
    });
    sqlx::query(
        "UPDATE learning_run_phases
         SET state='awaiting_summary', answered_count=$2, correct_count=$3, summary=$4
         WHERE id=$1 AND run_id=$5 AND state='active'",
    )
    .bind(phase_id)
    .bind(answered_count as i32)
    .bind(correct_count as i32)
    .bind(summary)
    .bind(row.id)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    sqlx::query(
        "UPDATE learning_runs SET phase_state='awaiting_summary' WHERE id=$1 AND phase_state='active'",
    )
    .bind(row.id)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(true)
}

pub(in crate::learning_tasks) async fn record(
    tx: &mut Tx<'_>,
    context: AnswerContext<'_>,
    answer: GradedAnswer,
    request_key: Uuid,
    h: Vec<u8>,
    cache: Option<&BoardFingerprints>,
) -> Result<Uuid, AppError> {
    let AnswerContext {
        auth,
        row,
        qs,
        q,
        ans,
        access,
        lists,
        invitation_rewards_enabled,
        memory_enabled,
        ranking_enabled,
    } = context;
    let GradedAnswer {
        submitted,
        normalized,
        correct,
        grading_version,
        practice,
    } = answer;
    let id = row.id;
    let task_id = row.task_id;
    let at = now(tx).await?;
    let answer_id = Uuid::now_v7();
    sqlx::query("INSERT INTO learning_answers(id,run_id,question_id,request_key,request_hash,submitted_answer,normalized_answer,is_correct,accepted_at,grading_version,cycle_unit_id,is_repeat) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)").bind(answer_id).bind(id).bind(q.id).bind(request_key).bind(h).bind(submitted).bind(normalized).bind(correct).bind(at).bind(grading_version).bind(q.cycle_unit_id).bind(q.practice_kind!="new").execute(&mut **tx).await.map_err(AppError::internal)?;
    use crate::learning_tasks::adaptive;
    let adaptive_run = row.practice_mode.as_deref() == Some(adaptive::MODE);
    let mut target_count = Some(row.target_count);
    let skill_run = row.practice_mode.as_deref() == Some(super::super::skills::MODE);
    if skill_run {
        plans::cover(tx, q.cycle_unit_id, answer_id).await?;
        super::super::skills::record(tx, q, answer_id, correct, at).await?;
        if let Some(phase_id) = q.phase_id {
            sqlx::query(
                "UPDATE learning_run_phases p
                 SET answered_count=(SELECT count(*) FROM learning_questions x
                                     JOIN learning_answers y ON y.question_id=x.id
                                     WHERE x.phase_id=p.id),
                     correct_count=(SELECT count(*) FROM learning_questions x
                                   JOIN learning_answers y ON y.question_id=x.id
                                   WHERE x.phase_id=p.id AND y.is_correct)
                 WHERE p.id=$1 AND p.run_id=$2",
            )
            .bind(phase_id)
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        }
    } else if adaptive_run {
        target_count = adaptive::record(tx, &context, answer_id, &practice, correct).await?;
    } else {
        plans::cover(tx, q.cycle_unit_id, answer_id).await?;
    }
    if !adaptive_run && !skill_run && row.practice_mode.is_some() {
        match practice {
            PracticeEvidence::TranslationIndependent => mastery::record(tx, q, true, true).await?,
            PracticeEvidence::TranslationMistake => mastery::record(tx, q, false, true).await?,
            PracticeEvidence::TranslationAssisted => mastery::schedule_assisted(tx, q).await?,
            PracticeEvidence::TranslationDeferred => mastery::defer_unconfirmed(tx, q).await?,
            PracticeEvidence::Speech if !correct => mastery::defer_unconfirmed(tx, q).await?,
            PracticeEvidence::Standard | PracticeEvidence::Speech => {
                mastery::record(
                    tx,
                    q,
                    correct,
                    matches!(
                        row.question_type.as_str(),
                        crate::question_bank::learning::FORM_SPELLING
                            | crate::question_bank::learning::MULTI_SELECT
                    ),
                )
                .await?;
            }
        }
        if practice == PracticeEvidence::Standard && !correct {
            let remaining = qs
                .iter()
                .filter(|other| {
                    other.id != q.id && !ans.contains_key(&other.id) && access.can_practice(other)
                })
                .count();
            if mastery::retry(tx, row, q, remaining, ranking_enabled).await? {
                target_count = Some(row.target_count + 1);
            }
        }
    }
    let (answered, correct_count): (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER(WHERE is_correct) FROM learning_answers WHERE run_id=$1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut completed = false;
    if skill_run {
        finish_skill_phase(tx, row, q).await?;
    }
    if !skill_run
        && let Some(target_count) = target_count.filter(|&target| answered == i64::from(target))
    {
        completed = true;
        let completion_id = Uuid::now_v7();
        sqlx::query("INSERT INTO learning_completions(id,run_id,task_id,user_id,task_type,business_day,task_revision,target_count,answered_count,correct_count,completed_at,generation_version,grading_version,question_type) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)").bind(completion_id).bind(id).bind(task_id).bind(auth.subject).bind(row.task_type).bind(row.business_day).bind(row.task_revision).bind(target_count).bind(answered as i32).bind(correct_count as i32).bind(at).bind(&row.generation_version).bind(&row.grading_version).bind(&row.question_type).execute(&mut **tx).await.map_err(AppError::internal)?;
        sqlx::query("UPDATE learning_runs SET state='completed' WHERE id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        if access.practice_run.is_none() {
            rewards::settle_completion_in(tx, completion_id).await?;
            crate::invitations::service::settle_qualified_in(
                tx,
                completion_id,
                auth.subject,
                invitation_rewards_enabled,
            )
            .await?;
        }
    }
    // Source owners can cross their deletion deadline while locks are held.
    let final_access = if let Some(cache) = progress_cache(cache, row, qs) {
        board_run_sources(tx, auth, lists, row, qs, Some(cache)).await?
    } else {
        sources_for_questions(tx, auth, lists, row, qs).await?
    };
    if !final_access.can_practice(q)
        || (row.cycle_id.is_none() && qs.iter().any(|q| !final_access.available(q)))
    {
        return Err(unavailable());
    }
    // A run kept alive only by a deleted source ends with this completion. Archive
    // the task in the same transaction so no later run can be started from it.
    if completed && !access.grace.is_empty() {
        sqlx::query(
            "UPDATE learning_tasks SET state='archived',revision=revision+1 WHERE id=$1 AND state='active'",
        )
        .bind(task_id)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        sqlx::query(
            "UPDATE learning_runs SET state='cancelled' WHERE task_id=$1 AND state='active' AND id<>$2",
        )
        .bind(task_id)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    if completed && !access.grace.is_empty() {
        plans::cancel_cycles(tx, task_id).await?;
    }
    if memory_enabled
        && !adaptive_run
        && access.practice_run.is_none()
        && grading_version == GRADING_VERSION
        && q.practice_kind != "retry"
        && !q.spelling_hint_seen
        && (!skill_run
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(
               SELECT FROM learning_tasks t JOIN learning_runs r ON r.task_id=t.id
               JOIN learning_questions q ON q.run_id=r.id
               JOIN learning_skill_slots s ON s.question_id=q.id
               WHERE q.id=$1 AND t.direct_practice_key IS NULL AND NOT s.exposed
               AND q.answer_snapshot->>'form_spelling'='true')",
            )
            .bind(q.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?)
    {
        crate::learning_memory::record_answer(tx, auth.subject, row, q, answer_id, &final_access)
            .await?;
    }
    learner(tx, auth).await?;
    let end = now(tx).await?;
    if row.expires_at.is_some_and(|e| e <= end) {
        return Err(unavailable());
    }
    Ok(answer_id)
}
