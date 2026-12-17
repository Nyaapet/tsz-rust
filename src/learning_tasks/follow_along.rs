//! Spoken answers use the task's current question and the shared assessment lifecycle.
use super::{dto::*, question::AnswerSnapshot, repository::*};
use crate::{
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    follow_along::{
        dto::FollowAlongOutcome,
        service::saved_attempt,
        source::{Question, TaskPrompt, frozen_audio_key},
    },
};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

/// Version of the task answer grading contract, shared with older readers of task history.
/// The provider decision version is tracked separately on each assessment attempt.
pub(super) const GRADING_VERSION: &str = "azure_word_follow_along_v1";

pub(crate) struct TaskRun {
    task: LearningTask,
    run: RunRow,
}

pub(crate) async fn begin_run<'a>(
    pool: &'a PgPool,
    auth: &AuthUser,
    id: Uuid,
) -> Result<(Tx<'a>, TaskRun), AppError> {
    let task_id = run_task(pool, auth, id).await?;
    let lists = task_lists(pool, auth, task_id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    let task = task(&mut tx, auth, task_id).await?;
    let run = run(&mut tx, auth, id).await?;
    Ok((tx, TaskRun { task, run }))
}

pub(crate) struct CurrentQuestion {
    pub question: Question,
    pub key: String,
    pub practice_run: Option<String>,
}

pub(crate) fn question_view(
    row: &QuestionRow,
    prompt: &TaskPrompt,
    visible: bool,
) -> Option<LearningFollowAlongQuestion> {
    let view = prompt
        .question(
            row.id,
            row.position + 1,
            row.entry_id?,
            row.source_membership_id,
        )
        .view(visible);
    Some(view.into())
}

impl From<crate::follow_along::dto::FollowAlongQuestion> for LearningFollowAlongQuestion {
    fn from(view: crate::follow_along::dto::FollowAlongQuestion) -> Self {
        Self {
            id: view.id,
            position: view.position,
            word: view.word,
            part_of_speech: view.part_of_speech,
            ipa: view.ipa,
            locale: view.locale,
            meanings: view.meanings,
            content_available: view.content_available,
        }
    }
}

pub(crate) async fn require_current(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    context: &TaskRun,
    id: Uuid,
) -> Result<CurrentQuestion, AppError> {
    let qs = questions(tx, context.run.id).await?;
    let answered = answers(tx, context.run.id).await?;
    let access =
        sources_for_questions(tx, auth, &context.task.wordlist_ids, &context.run, &qs).await?;
    let at = now(tx).await?;
    if context.task.state != LearningTaskState::Active
        || effective_run_state(&context.run, &qs, &access, at) != LearningRunState::Active
    {
        return Err(unavailable());
    }
    let row = qs
        .iter()
        .find(|q| !answered.contains_key(&q.id) && access.can_practice(q))
        .filter(|q| q.id == id)
        .ok_or_else(crate::follow_along::service::changed)?;
    let snapshot: AnswerSnapshot =
        serde_json::from_value(row.answer_snapshot.clone()).map_err(AppError::internal)?;
    let prompt = snapshot.follow_along.ok_or_else(unavailable)?;
    let question = prompt.question(
        row.id,
        row.position + 1,
        row.entry_id.ok_or_else(unavailable)?,
        row.source_membership_id,
    );
    let key = frozen_audio_key(tx, &question)
        .await?
        .ok_or_else(unavailable)?;
    Ok(CurrentQuestion {
        question,
        key,
        practice_run: access.practice_run,
    })
}

pub(crate) async fn attach_attempt_parent(tx: &mut Tx<'_>, q: &Question) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO follow_along_questions(id,learning_question_id,position,entry_id,membership_id,publication_id,form_id,asset_id,snapshot)
         VALUES ($1,$1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(id) DO NOTHING",
    )
    .bind(q.id)
    .bind(q.position)
    .bind(q.entry_id)
    .bind(q.membership_id)
    .bind(q.publication_id)
    .bind(q.form_id)
    .bind(q.asset_id)
    .bind(Json(&q.snapshot.0))
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

pub(crate) async fn grade(
    tx: &mut Tx<'_>,
    q: &QuestionRow,
    prompt: &TaskPrompt,
    answer: &str,
    attempt_id: Option<Uuid>,
) -> Result<LearningFollowAlongOutcome, AppError> {
    if !answer.is_empty() {
        return Err(invalid("跟读须使用录音评测"));
    }
    let Some(attempt_id) = attempt_id else {
        return Ok(LearningFollowAlongOutcome::Skipped);
    };
    let outcome = saved_attempt(tx, q.id, attempt_id)
        .await?
        .filter(|attempt| !attempt.canceled)
        .and_then(|attempt| attempt.outcome);
    let outcome = match outcome {
        Some(FollowAlongOutcome::Confirmed) => LearningFollowAlongOutcome::Confirmed,
        Some(FollowAlongOutcome::Uncertain) => LearningFollowAlongOutcome::Uncertain,
        _ => {
            return Err(AppError::conflict(
                ErrorCode::LearningRunUnavailable,
                None,
                "本次录音没有可提交的跟读结果",
            ));
        }
    };
    let question = prompt.question(
        q.id,
        q.position + 1,
        q.entry_id.ok_or_else(unavailable)?,
        q.source_membership_id,
    );
    frozen_audio_key(tx, &question)
        .await?
        .ok_or_else(unavailable)?;
    Ok(outcome)
}
