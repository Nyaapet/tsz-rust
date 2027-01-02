pub(crate) mod remedy;

use super::{TranslationJudgment as Judgment, review::ReviewAdmission, *};
use crate::{
    api::{ApiJson, ApiPath},
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    learning_tasks::{
        dto::{LearningQuestion, LearningRun, LearningRunState, LearningTaskState},
        question::AnswerSnapshot,
        repository::*,
        service::{
            answers::{self as settlement, AnswerContext, GradedAnswer, PracticeEvidence},
            match_hash,
        },
        skills,
    },
    platform::hash_json as hash,
    state::AppState,
};
use axum::{Json, extract::State};
use chrono::Duration;
use sqlx::types::Json as DbJson;

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranslationAction {
    Submit,
    Rewrite,
    Retry,
    Reveal,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitLearningTranslation {
    pub(crate) idempotency_key: Uuid,
    action: TranslationAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, max_length = 600)]
    answer: Option<String>,
}

impl SubmitLearningTranslation {
    pub(crate) fn validate(&mut self) -> Result<(), AppError> {
        match (self.action, self.answer.as_mut()) {
            (TranslationAction::Submit | TranslationAction::Rewrite, Some(answer)) => {
                if answer.chars().count() > 600
                    || answer
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                    || answer.trim().is_empty()
                {
                    return Err(invalid("请输入 1–600 字的英文作答"));
                }
                *answer = answer.trim().to_owned();
            }
            (TranslationAction::Retry | TranslationAction::Reveal, None) => {}
            _ => return Err(invalid("作答格式与当前翻译步骤不符")),
        }
        Ok(())
    }
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningTranslationReceipt {
    run: LearningRun,
    question: LearningQuestion,
}

#[utoipa::path(post,path="/api/v1/me/learning-runs/{id}/questions/{question_id}/translation",tag="learning_tasks",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("question_id"=Uuid,Path)),request_body=SubmitLearningTranslation,responses((status=200,description="翻译题当前步骤",body=LearningTranslationReceipt),(status=400,description="作答无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="资源不存在"),(status=409,description="版本、请求键、步骤或来源冲突"),(status=422,description="JSON 不符合契约"),(status=503,description="判定暂时繁忙，未消耗判定机会")))]
pub async fn submit(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((run_id, question_id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(mut input): ApiJson<SubmitLearningTranslation>,
) -> Result<Json<LearningTranslationReceipt>, AppError> {
    if !capable(&headers) {
        return Err(conflict("请更新客户端后继续翻译练习"));
    }
    input.validate()?;
    let handle = QuestionHandle {
        state: &state,
        auth: &auth,
        run_id,
        question_id,
    };
    let work = handle.update(Event::Request(input)).await?;
    if let Some((work, admission)) = work {
        let assessment =
            if let (Some(reviewer), Some(admission)) = (&state.translation_reviewer, admission) {
                reviewer
                    .assess(admission, &work.example, &work.answer)
                    .await
            } else {
                None
            };
        handle.update(Event::Reviewed(work.id, assessment)).await?;
    }
    Ok(Json(handle.receipt().await?))
}

struct QuestionHandle<'a> {
    state: &'a AppState,
    auth: &'a AuthUser,
    run_id: Uuid,
    question_id: Uuid,
}

enum Event {
    Request(SubmitLearningTranslation),
    Reviewed(Uuid, Option<TranslationAssessment>),
}

pub(crate) struct ReviewWork {
    pub id: Uuid,
    pub answer: String,
    pub example: TranslationExample,
}

impl QuestionHandle<'_> {
    async fn update(
        &self,
        event: Event,
    ) -> Result<Option<(ReviewWork, Option<ReviewAdmission<'_>>)>, AppError> {
        let pool = &self.state.pool;
        let task_id = run_task(pool, self.auth, self.run_id).await?;
        let lists = task_lists(pool, self.auth, task_id).await?;
        let mut tx = begin(pool, self.auth, &lists).await?;
        let task = task(&mut tx, self.auth, task_id).await?;
        let row = run(&mut tx, self.auth, self.run_id).await?;
        let mut qs = questions(&mut tx, self.run_id).await?;
        let q = self.question(&qs)?;
        let access = sources_for_questions(&mut tx, self.auth, &lists, &row, &qs).await?;
        if !access.can_practice(q) {
            return Err(unavailable());
        }
        let snapshot: AnswerSnapshot =
            serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
        let example = snapshot
            .translation
            .ok_or_else(|| invalid("该题不是翻译题"))?;
        let mut progress = q
            .translation_progress
            .as_ref()
            .map(|p| p.0.clone())
            .unwrap_or_default();
        let time = now(&mut tx).await?;
        match &event {
            Event::Request(input) => {
                if !progress.register(input)? {
                    return Ok(None);
                }
            }
            Event::Reviewed(id, _) => {
                // A reveal, superseded lease or expired review cannot change a settled answer.
                if !progress.review_is_live(*id, time) {
                    return Ok(None);
                }
            }
        }
        if row.practice_mode.as_deref() == Some(skills::MODE) {
            if row.phase_state != "active" {
                return Err(conflict("请先查看本轮总结，再进入下一轮"));
            }
            if q.phase_index != Some(row.active_phase_index) {
                return Err(conflict("请按阶段顺序完成当前题目"));
            }
        }
        let ans = answers(&mut tx, self.run_id).await?;
        if task.state != LearningTaskState::Active
            || effective_run_state(&row, &qs, &access, time) != LearningRunState::Active
        {
            return Err(unavailable());
        }
        if qs
            .iter()
            .filter(|other| {
                row.practice_mode.as_deref() != Some(skills::MODE)
                    || other.phase_index == Some(row.active_phase_index)
            })
            .find(|other| !ans.contains_key(&other.id) && access.can_practice(other))
            .is_none_or(|next| next.id != q.id)
        {
            return Err(conflict("请先完成当前题目"));
        }
        let skill = row.practice_mode.as_deref() == Some(skills::MODE);
        let work = progress.advance(
            event,
            &example,
            time,
            skill,
            self.state.translation_reviewer.is_some() && access.practice_run.is_none(),
        )?;
        // First-pass adaptive questions defer the model answer and the guided rewrite.
        if q.feedback_pending
            && q.practice_kind == "new"
            && work.is_none()
            && progress
                .first
                .as_ref()
                .is_some_and(|attempt| attempt.assessment.is_some() && !attempt.retryable)
        {
            progress.completed = true;
        }
        // Admit remote work before committing the check lease, attempt and request key.
        let admission = match (&work, &self.state.translation_reviewer) {
            (Some(_), Some(reviewer)) => Some(reviewer.admit(self.state, self.auth.subject).await?),
            _ => None,
        };
        sqlx::query("UPDATE learning_questions SET translation_progress=$2 WHERE id=$1")
            .bind(q.id)
            .bind(DbJson(&progress))
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        if progress.completed {
            // Settlement also reads the row passed by reference. Keep it aligned
            // with the just-saved progress, including the final exact match.
            let index = qs
                .iter()
                .position(|row| row.id == self.question_id)
                .ok_or_else(unavailable)?;
            qs[index].translation_progress = Some(DbJson(progress.clone()));
            let context = AnswerContext {
                auth: self.auth,
                row: &row,
                qs: &qs,
                q: &qs[index],
                ans: &ans,
                access: &access,
                lists: &lists,
                invitation_rewards_enabled: self.state.invitation_reward_amount.is_some(),
                memory_enabled: false,
                ranking_enabled: self.state.multiselect_review_enabled
                    && self.state.vocabulary_agent.is_some(),
            };
            let digest = hash(&progress.requests)?;
            settlement::record(
                &mut tx,
                context,
                progress.graded_answer(),
                Uuid::now_v7(),
                digest,
                None,
            )
            .await?;
        }
        tx.commit().await.map_err(AppError::internal)?;
        Ok(work.map(|work| (work, admission)))
    }

    fn question<'q>(&self, questions: &'q [QuestionRow]) -> Result<&'q QuestionRow, AppError> {
        questions
            .iter()
            .find(|q| q.id == self.question_id)
            .ok_or_else(|| AppError::not_found("题目不存在"))
    }

    async fn receipt(&self) -> Result<LearningTranslationReceipt, AppError> {
        let pool = &self.state.pool;
        let id = run_task(pool, self.auth, self.run_id).await?;
        let lists = task_lists(pool, self.auth, id).await?;
        let mut tx = begin(pool, self.auth, &lists).await?;
        task(&mut tx, self.auth, id).await?;
        let row = run(&mut tx, self.auth, self.run_id).await?;
        let qs = questions(&mut tx, self.run_id).await?;
        let q = self.question(&qs)?;
        let access = sources_for_questions(&mut tx, self.auth, &lists, &row, &qs).await?;
        let ans = answers(&mut tx, self.run_id).await?;
        let mut response = LearningTranslationReceipt {
            run: run_view(&mut tx, &row, &qs, &access).await?,
            question: question_view(q, ans.get(&q.id), &access, &row.question_type)?,
        };
        if row.practice_mode.as_deref() == Some(skills::MODE) {
            skills::groups(&mut tx, &row, std::slice::from_mut(&mut response.question)).await?;
        }
        tx.commit().await.map_err(AppError::internal)?;
        Ok(response)
    }
}

impl TranslationProgress {
    fn advance(
        &mut self,
        event: Event,
        example: &TranslationExample,
        time: DateTime<Utc>,
        skill: bool,
        remote_allowed: bool,
    ) -> Result<Option<ReviewWork>, AppError> {
        match event {
            Event::Request(input) => {
                let work = self.apply(input, example, time)?;
                if skill && work.is_some() && !remote_allowed {
                    self.accept_review(None);
                    return Ok(None);
                }
                Ok(work)
            }
            Event::Reviewed(_, assessment) => {
                self.finish_review(assessment, skill);
                Ok(None)
            }
        }
    }

    pub(crate) fn register(&mut self, input: &SubmitLearningTranslation) -> Result<bool, AppError> {
        let digest = hash(input)?;
        if let Some((_, stored)) = self
            .requests
            .iter()
            .find(|(id, _)| *id == input.idempotency_key)
        {
            match_hash(stored, &digest)?;
            return Ok(false);
        }
        if self.completed {
            return Err(AppError::conflict(
                ErrorCode::LearningAlreadyAnswered,
                None,
                "该题已完成",
            ));
        }
        self.requests.push((input.idempotency_key, digest));
        Ok(true)
    }

    pub(crate) fn review_is_live(&self, id: Uuid, now: DateTime<Utc>) -> bool {
        !self.completed
            && self
                .rewrite
                .as_ref()
                .or(self.first.as_ref())
                .is_some_and(|check| check.review_id == id && check.pending(now))
    }

    pub(crate) fn class_grade(&self) -> Option<(bool, bool)> {
        self.completed.then(|| {
            let meaning = self
                .first
                .as_ref()
                .and_then(|check| check.assessment.as_ref())
                .map(|a| a.meaning);
            (
                meaning == Some(Judgment::Correct),
                matches!(meaning, Some(Judgment::Correct | Judgment::NeedsWork)),
            )
        })
    }

    fn active_check(&mut self) -> Option<&mut Check> {
        self.rewrite.as_mut().or(self.first.as_mut())
    }

    pub(crate) fn apply(
        &mut self,
        input: SubmitLearningTranslation,
        example: &TranslationExample,
        now: DateTime<Utc>,
    ) -> Result<Option<ReviewWork>, AppError> {
        let stage = self.stage(now);
        let check = match (input.action, input.answer, stage) {
            (TranslationAction::Submit, Some(answer), TranslationStage::Answer) => {
                self.first.insert(Check::new(answer, now))
            }
            (TranslationAction::Rewrite, Some(answer), TranslationStage::Rewrite) => {
                self.rewrite.insert(Check::new(answer, now))
            }
            (TranslationAction::Retry, None, TranslationStage::Review) => {
                let check = self
                    .active_check()
                    .filter(|c| c.can_retry(now))
                    .ok_or_else(|| conflict("这次判定已结束，可查看参考句"))?;
                check.attempts += 1;
                check.assessment = None;
                check.retryable = false;
                check.review_id = Uuid::now_v7();
                check.review_until = now + Duration::seconds(12);
                check
            }
            (TranslationAction::Reveal, None, _) => {
                self.completed = true;
                return Ok(None);
            }
            _ => return Err(conflict("翻译步骤已更新，请恢复本题进度")),
        };
        if let Some(exact) = review::exact(example, &check.answer) {
            self.accept_review(Some(exact));
            Ok(None)
        } else {
            Ok(Some(ReviewWork {
                id: check.review_id,
                answer: check.answer.clone(),
                example: example.clone(),
            }))
        }
    }

    pub(crate) fn accept_review(&mut self, assessment: Option<TranslationAssessment>) {
        self.finish_review(assessment, false);
    }

    fn finish_review(&mut self, assessment: Option<TranslationAssessment>, retry_uncertain: bool) {
        let rewrite = self.rewrite.is_some();
        let check = self.active_check().expect("review has a submission");
        // If only meaning is inconclusive, preserve the separate target judgment.
        check.retryable = assessment
            .as_ref()
            .is_none_or(|a| retry_uncertain && a.meaning == Judgment::Uncertain);
        check.assessment = Some(assessment.unwrap_or_else(TranslationAssessment::uncertain));
        self.completed = !check.retryable
            && (rewrite
                || check
                    .assessment
                    .as_ref()
                    .is_some_and(TranslationAssessment::independent_use));
    }

    fn graded_answer(&self) -> GradedAnswer {
        let first = self.first.as_ref().and_then(|c| c.assessment.as_ref());
        let correct = first.is_some_and(|a| a.meaning == Judgment::Correct);
        let practice = match first {
            Some(a) if a.independent_use() => PracticeEvidence::TranslationIndependent,
            Some(a) if a.meaning == Judgment::NeedsWork => PracticeEvidence::TranslationMistake,
            Some(a)
                if a.meaning == Judgment::Correct
                    && self
                        .rewrite
                        .as_ref()
                        .and_then(|c| c.assessment.as_ref())
                        .is_some_and(TranslationAssessment::independent_use) =>
            {
                PracticeEvidence::TranslationAssisted
            }
            _ => PracticeEvidence::TranslationDeferred,
        };
        let submitted = self
            .first
            .as_ref()
            .map(|c| c.answer.clone())
            .unwrap_or_default();
        GradedAnswer {
            normalized: review::sentence_key(&submitted),
            submitted,
            correct,
            grading_version: GRADING,
            practice,
        }
    }
}

impl Check {
    fn new(answer: String, now: DateTime<Utc>) -> Self {
        Self {
            answer,
            assessment: None,
            retryable: false,
            review_until: now + Duration::seconds(12),
            review_id: Uuid::now_v7(),
            attempts: 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> TranslationExample {
        TranslationExample {
            sentence_id: Uuid::now_v7(),
            clues: vec![],
            reference: "Centre it.".into(),
            exact_alternatives: vec![],
            verified_answers: vec!["Centre it.".into()],
            target_word: "centre".into(),
            target_forms: vec!["centre".into()],
            part_of_speech: "verb".into(),
            sense_definition: "使居中".into(),
        }
    }
    fn action(action: TranslationAction, answer: Option<&str>) -> Event {
        Event::Request(SubmitLearningTranslation {
            idempotency_key: Uuid::now_v7(),
            action,
            answer: answer.map(String::from),
        })
    }
    #[test]
    fn unresolved_meaning_keeps_the_separate_usage_judgment_and_allows_one_retry() {
        let mut progress = TranslationProgress::default();
        let example = example();
        let now = Utc::now();
        let review = progress
            .advance(
                action(TranslationAction::Submit, Some("Centre this.")),
                &example,
                now,
                true,
                true,
            )
            .unwrap()
            .unwrap();
        progress
            .advance(
                Event::Reviewed(
                    review.id,
                    Some(TranslationAssessment {
                        meaning: Judgment::Uncertain,
                        target_usage: Judgment::Correct,
                        comment: None,
                    }),
                ),
                &example,
                now,
                true,
                true,
            )
            .unwrap();
        let view = progress.view(&example, now);
        assert!(view.can_retry);
        assert_eq!(
            view.first_assessment.unwrap().target_usage,
            Judgment::Correct
        );
        assert!(
            progress
                .advance(
                    action(TranslationAction::Retry, None),
                    &example,
                    now,
                    true,
                    false
                )
                .unwrap()
                .is_none()
        );
        assert!(!progress.view(&example, now).can_retry);
        progress
            .advance(
                action(TranslationAction::Reveal, None),
                &example,
                now,
                true,
                false,
            )
            .unwrap();
        assert!(!progress.skill_grade().graded);
        assert_eq!(progress.remedy_grade(), None);
    }

    #[test]
    fn rewrite_is_not_an_independent_first_answer_and_explicit_skip_is_graded() {
        let mut progress = TranslationProgress::default();
        let example = example();
        let now = Utc::now();
        let review = progress
            .advance(
                action(TranslationAction::Submit, Some("Put this in the middle.")),
                &example,
                now,
                true,
                true,
            )
            .unwrap()
            .unwrap();
        progress
            .advance(
                Event::Reviewed(
                    review.id,
                    Some(TranslationAssessment {
                        meaning: Judgment::Correct,
                        target_usage: Judgment::NeedsWork,
                        comment: None,
                    }),
                ),
                &example,
                now,
                true,
                true,
            )
            .unwrap();
        assert!(
            progress
                .advance(
                    action(TranslationAction::Rewrite, Some("Centre it.")),
                    &example,
                    now,
                    true,
                    false
                )
                .unwrap()
                .is_none()
        );
        assert!(progress.graded_answer().correct);
        let grade = progress.skill_grade();
        assert!(grade.graded && grade.assisted_use && !grade.independent_use);
        assert_eq!(progress.remedy_grade(), Some(true));
        let mut skipped = TranslationProgress::default();
        skipped
            .advance(
                action(TranslationAction::Reveal, None),
                &example,
                now,
                true,
                false,
            )
            .unwrap();
        assert!(skipped.skill_grade().graded);
        assert!(!skipped.graded_answer().correct);
        assert_eq!(skipped.remedy_grade(), Some(false));
    }
}
