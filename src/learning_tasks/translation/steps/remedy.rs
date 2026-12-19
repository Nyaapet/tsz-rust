//! A correction owns its review lease, idempotency keys and frozen sentence.
//! It never writes an answer to the main run or increments learning evidence.
use super::*;
use crate::learning_tasks::skills::remedies::SkillRemedy;

#[derive(sqlx::FromRow)]
struct Attempt {
    question_id: Uuid,
    snapshot: DbJson<AnswerSnapshot>,
    translation_progress: Option<DbJson<TranslationProgress>>,
    answered_at: Option<DateTime<Utc>>,
}

#[utoipa::path(post,path="/api/v1/me/learning-runs/{id}/remedies/{remedy_id}/translation",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("remedy_id"=Uuid,Path)),request_body=SubmitLearningTranslation,responses((status=200,description="补练翻译当前步骤",body=SkillRemedy),(status=400,description="作答无效"),(status=401,description="会话失效"),(status=403,description="需要学生资格"),(status=404,description="练习不存在"),(status=409,description="步骤或来源冲突"),(status=422,description="JSON 不符合契约"),(status=503,description="判定暂时繁忙，未消耗判定机会")))]
pub(crate) async fn submit(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((run_id, remedy_id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(mut input): ApiJson<SubmitLearningTranslation>,
) -> Result<Json<SkillRemedy>, AppError> {
    if !capable(&headers) || !skills::capable(&headers) {
        return Err(conflict("请更新客户端后继续翻译练习"));
    }
    input.validate()?;
    let task_id = run_task(&state.pool, &auth, run_id).await?;
    let lists = task_lists(&state.pool, &auth, task_id).await?;
    let mut event = Event::Request(input);
    loop {
        let mut tx = begin(&state.pool, &auth, &lists).await?;
        let plan = task(&mut tx, &auth, task_id).await?;
        let row = run(&mut tx, &auth, run_id).await?;
        let at = now(&mut tx).await?;
        if row.practice_mode.as_deref() != Some(skills::MODE)
            || row.state != LearningRunState::Completed
            || plan.state != LearningTaskState::Active
            || plan.ends_at.is_some_and(|t| t <= at)
        {
            return Err(unavailable());
        }
        let mut qs = questions(&mut tx, run_id).await?;
        let access = sources_for_questions(&mut tx, &auth, &lists, &row, &qs).await?;
        let attempt = sqlx::query_as::<_, Attempt>(
            "SELECT question_id,snapshot,translation_progress,answered_at
             FROM learning_skill_remedies WHERE id=$1 AND run_id=$2 FOR UPDATE",
        )
        .bind(remedy_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(unavailable)?;
        let q = qs
            .iter_mut()
            .find(|q| q.id == attempt.question_id)
            .ok_or_else(unavailable)?;
        if !access.can_practice(q) {
            return Err(unavailable());
        }
        let example = attempt
            .snapshot
            .translation
            .as_ref()
            .ok_or_else(|| invalid("该题不是翻译题"))?;
        let mut progress = attempt
            .translation_progress
            .map(|p| p.0)
            .unwrap_or_default();
        if progress.completed != attempt.answered_at.is_some() {
            return Err(unavailable());
        }
        let active = match &event {
            Event::Request(input) => progress.register(input)?,
            Event::Reviewed(id, _) => progress.review_is_live(*id, at),
        };
        if active {
            let work = progress.advance(
                event,
                example,
                at,
                true,
                state.translation_reviewer.is_some() && access.practice_run.is_none(),
            )?;
            let admission = if let (Some(_), Some(reviewer)) = (&work, &state.translation_reviewer)
            {
                Some(reviewer.admit(&state, auth.subject).await?)
            } else {
                None
            };
            let (key, digest) = progress.requests.last().ok_or_else(unavailable)?;
            if sqlx::query_scalar::<_,bool>(
                "SELECT EXISTS(SELECT FROM learning_skill_remedies WHERE run_id=$1 AND answer_key=$2 AND id<>$3)")
                .bind(run_id).bind(key).bind(remedy_id).fetch_one(&mut *tx).await.map_err(AppError::internal)? {
                return Err(conflict("重复提交的内容不同"));
            }
            let correct = progress.remedy_grade();
            sqlx::query(
                "UPDATE learning_skill_remedies SET translation_progress=$2,answer_key=$3,
                answer_hash=$4,correct=$5,answered_at=$6,graded=$7 WHERE id=$1",
            )
            .bind(remedy_id)
            .bind(DbJson(&progress))
            .bind(progress.completed.then_some(key))
            .bind(progress.completed.then_some(digest))
            .bind(progress.completed.then_some(correct.unwrap_or(false)))
            .bind(progress.completed.then_some(at))
            .bind(correct.is_some())
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            if let Some(work) = work {
                let reviewer = state
                    .translation_reviewer
                    .as_ref()
                    .ok_or_else(unavailable)?;
                let admission = admission.ok_or_else(unavailable)?;
                tx.commit().await.map_err(AppError::internal)?;
                let result = reviewer
                    .assess(admission, &work.example, &work.answer)
                    .await;
                event = Event::Reviewed(work.id, result);
                continue;
            }
        }
        let completed = progress.completed;
        let is_correct = progress.remedy_grade();
        q.prompt_snapshot =
            serde_json::to_value(super::super::prompt(example)).map_err(AppError::internal)?;
        q.answer_snapshot =
            serde_json::to_value(&attempt.snapshot.0).map_err(AppError::internal)?;
        q.translation_progress = Some(DbJson(progress));
        let mut question = question_view(q, None, &access, &row.question_type)?;
        skills::groups(&mut tx, &row, std::slice::from_mut(&mut question)).await?;
        question.id = remedy_id;
        question.answered = completed;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(Json(SkillRemedy {
            status: if completed { "answered" } else { "ready" }.into(),
            remedy_id: Some(remedy_id),
            question: Some(question),
            is_correct,
        }));
    }
}
