//! Corrections reuse the already authorized parent material without inserting
//! another learning answer, changing coverage, or reopening a completed run.
use super::MODE;
use crate::{
    api::{ApiJson, ApiPath},
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{
        dto::{LearningQuestion, LearningRunState, LearningTaskState},
        question::{AnswerSnapshot, grade_spelling},
        repository::*,
    },
    platform::hash_json,
    question_bank::learning::grade,
    state::AppState,
};
use axum::{Json, extract::State};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::types::Json as DbJson;
use utoipa::ToSchema;
use uuid::Uuid;
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestRemedy {
    pub idempotency_key: Uuid,
}
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitRemedy {
    pub idempotency_key: Uuid,
    pub answer: String,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillRemedy {
    pub status: String,
    #[schema(required = true)]
    pub remedy_id: Option<Uuid>,
    #[schema(required = true)]
    pub question: Option<LearningQuestion>,
    #[schema(required = true)]
    pub is_correct: Option<bool>,
}
#[derive(sqlx::FromRow)]
struct Attempt {
    graded: bool,
    translation_progress: Option<DbJson<crate::learning_tasks::translation::TranslationProgress>>,
    id: Uuid,
    question_id: Uuid,
    issue_key: Uuid,
    snapshot: DbJson<AnswerSnapshot>,
    answer_key: Option<Uuid>,
    answer_hash: Option<Vec<u8>>,
    correct: Option<bool>,
    answered_at: Option<DateTime<Utc>>,
}
fn budget(total: usize) -> usize {
    total.div_ceil(2).min(10)
}

#[utoipa::path(post,path="/api/v1/me/learning-runs/{id}/remedies/next",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=RequestRemedy,responses((status=200,body=SkillRemedy),(status=400,description="参数无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="练习不存在"),(status=409,description="状态或来源冲突"),(status=422,description="格式错误")))]
pub async fn next(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<RequestRemedy>,
) -> Result<Json<SkillRemedy>, AppError> {
    handle(&state, &auth, id, input.idempotency_key, None)
        .await
        .map(Json)
}
#[utoipa::path(post,path="/api/v1/me/learning-runs/{id}/remedies/{remedy_id}/answers",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("remedy_id"=Uuid,Path)),request_body=SubmitRemedy,responses((status=200,body=SkillRemedy),(status=400,description="答案无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="练习不存在"),(status=409,description="状态或来源冲突"),(status=422,description="格式错误")))]
pub async fn submit(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, remedy)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<SubmitRemedy>,
) -> Result<Json<SkillRemedy>, AppError> {
    handle(
        &state,
        &auth,
        id,
        input.idempotency_key,
        Some((remedy, input)),
    )
    .await
    .map(Json)
}

async fn handle(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    key: Uuid,
    submission: Option<(Uuid, SubmitRemedy)>,
) -> Result<SkillRemedy, AppError> {
    let task_id = run_task(&state.pool, auth, id).await?;
    let lists = task_lists(&state.pool, auth, task_id).await?;
    let mut tx = begin(&state.pool, auth, &lists).await?;
    let plan = task(&mut tx, auth, task_id).await?;
    let row = run(&mut tx, auth, id).await?;
    let at = now(&mut tx).await?;
    if row.practice_mode.as_deref() != Some(MODE)
        || row.state != LearningRunState::Completed
        || plan.state != LearningTaskState::Active
        || plan.ends_at.is_some_and(|t| t <= at)
    {
        return Err(unavailable());
    }
    let mut qs = questions(&mut tx, id).await?;
    let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
    let mut attempts: Vec<Attempt> = sqlx::query_as(
        "SELECT * FROM learning_skill_remedies WHERE run_id=$1 ORDER BY answered_at NULLS LAST,id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if let Some((remedy, input)) = submission {
        let selected = attempts
            .iter()
            .find(|r| r.id == remedy)
            .ok_or_else(unavailable)?;
        let q = qs
            .iter_mut()
            .find(|q| q.id == selected.question_id)
            .ok_or_else(unavailable)?;
        if !access.can_practice(q) {
            return Err(unavailable());
        }
        if selected.snapshot.translation.is_some() {
            return Err(invalid("请使用翻译补练入口"));
        }
        let hash = hash_json(&(remedy, &input))?;
        let correct = if let Some(correct) = selected.correct {
            if selected.answer_key != Some(key) || selected.answer_hash.as_ref() != Some(&hash) {
                return Err(conflict("补练已提交，请刷新进度"));
            }
            correct
        } else {
            if attempts.iter().any(|r| r.answer_key == Some(key)) {
                return Err(conflict("重复提交的内容不同"));
            }
            let answer = &selected.snapshot.0;
            let right = if input.answer == crate::learning_tasks::mastery::UNKNOWN {
                false
            } else if let Some(m) = &answer.multi_select {
                let selected: Vec<String> =
                    serde_json::from_str(&input.answer).map_err(|_| invalid("请选择本题的选项"))?;
                m.grade(&selected)?
            } else if !answer.custom_options.is_empty() {
                super::custom::grade(answer, q, &input.answer)?.1
            } else if answer.choice.is_some() {
                grade(answer, &input.answer)?.1
            } else {
                grade_spelling(answer, &input.answer)?.1
            };
            sqlx::query("UPDATE learning_skill_remedies SET answer_key=$2,answer_hash=$3,correct=$4,answered_at=$5 WHERE id=$1").bind(remedy).bind(key).bind(hash).bind(right).bind(at).execute(&mut *tx).await.map_err(AppError::internal)?;
            right
        };
        q.answer_snapshot =
            serde_json::to_value(&selected.snapshot.0).map_err(AppError::internal)?;
        let answer = AnswerRow {
            id: remedy,
            question_id: q.id,
            submitted_answer: input.answer,
            grading_version: String::new(),
            is_correct: correct,
            accepted_at: selected.answered_at.unwrap_or(at),
        };
        let mut question = question_view(q, Some(&answer), &access, &row.question_type)?;
        if selected.snapshot.dictation.is_none() {
            question.id = remedy;
        }
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(SkillRemedy {
            status: "answered".into(),
            is_correct: Some(correct),
            remedy_id: Some(remedy),
            question: Some(question),
        });
    }
    if let Some(found) = attempts.iter().find(|r| r.issue_key == key)
        && found.correct.is_some()
    {
        return Ok(SkillRemedy {
            status: "answered".into(),
            is_correct: found.correct.filter(|_| found.graded),
            remedy_id: Some(found.id),
            question: None,
        });
    }
    if !attempts.iter().any(|r| r.correct.is_none()) {
        let answers = answers(&mut tx, id).await?;
        let eligible:std::collections::HashSet<Uuid>=sqlx::query_scalar("SELECT a.question_id FROM learning_answers a JOIN learning_skill_evidence e ON e.answer_id=a.id WHERE a.run_id=$1 AND e.graded AND (NOT a.is_correct OR e.assisted)").bind(id).fetch_all(&mut *tx).await.map_err(AppError::internal)?.into_iter().collect();
        let mut delayed = false;
        let mut pending = vec![];
        if attempts.len() < budget(qs.len()) {
            for (index, q) in qs.iter().enumerate() {
                let a = answers.get(&q.id).ok_or_else(unavailable)?;
                if !eligible.contains(&q.id) || !access.can_practice(q) {
                    continue;
                }
                let previous: Vec<_> = attempts
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.question_id == q.id)
                    .collect();
                if previous.len() >= 2 || previous.iter().any(|(_, r)| r.correct == Some(true)) {
                    continue;
                }
                let (last, skip) = previous.last().map_or((a.accepted_at, 0), |(i, r)| {
                    (r.answered_at.unwrap_or(at), i + 1)
                });
                let another = |other: &QuestionRow| {
                    (other.entry_id, other.custom_item_id) != (q.entry_id, q.custom_item_id)
                };
                let spaced = if previous.is_empty() {
                    qs[index + 1..].iter().filter(|q| another(q)).count()
                } else {
                    0
                } + attempts[skip..]
                    .iter()
                    .filter(|r| qs.iter().any(|q| q.id == r.question_id && another(q)))
                    .count();
                if spaced < 3 && at < last + Duration::minutes(10) {
                    delayed = true;
                    continue;
                }
                pending.push((previous.len(), a.is_correct, index));
            }
        }
        let Some((prior, _, index)) = pending.into_iter().min() else {
            return Ok(SkillRemedy {
                status: if delayed { "cooldown" } else { "finished" }.into(),
                question: None,
                remedy_id: None,
                is_correct: None,
            });
        };
        let q = &qs[index];
        let mut snapshot: AnswerSnapshot =
            serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
        if snapshot.translation.is_some() {
            crate::learning_tasks::translation::rotate_remedy(&mut snapshot, prior);
        }
        super::custom::shuffle(&mut snapshot);
        let remedy = Uuid::now_v7();
        let issued=sqlx::query_as("INSERT INTO learning_skill_remedies(id,run_id,question_id,attempt,issue_key,snapshot) VALUES($1,$2,$3,$4,$5,$6) RETURNING *")
 .bind(remedy).bind(id).bind(q.id).bind((prior+1) as i16).bind(key).bind(DbJson(snapshot)).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
        attempts.push(issued);
    }
    let issued = attempts
        .iter()
        .find(|r| r.correct.is_none())
        .ok_or_else(unavailable)?;
    let q = qs
        .iter_mut()
        .find(|q| q.id == issued.question_id)
        .ok_or_else(unavailable)?;
    if !access.can_practice(q) {
        return Err(unavailable());
    }
    q.answer_snapshot = serde_json::to_value(&issued.snapshot.0).map_err(AppError::internal)?;
    if let Some(example) = &issued.snapshot.translation {
        q.prompt_snapshot =
            serde_json::to_value(crate::learning_tasks::translation::prompt(example))
                .map_err(AppError::internal)?;
        q.translation_progress = issued.translation_progress.clone();
    }
    let mut question = question_view(q, None, &access, &row.question_type)?;
    if issued.snapshot.dictation.is_none() {
        question.id = issued.id;
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(SkillRemedy {
        status: "ready".into(),
        question: Some(question),
        remedy_id: Some(issued.id),
        is_correct: None,
    })
}
#[test]
fn skill_retry_budget_and_spacing() {
    assert_eq!(
        [budget(1), budget(9), budget(20), budget(50)],
        [1, 5, 10, 10]
    );
}
