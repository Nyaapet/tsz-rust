//! Translation retains the shared review state machine but settles only class progress.
use super::{common::*, handler::assignment_v2, practice, remedies};
use crate::{
    api::{ApiJson, ApiPath},
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::translation::{
        LearningTranslationQuestion, ReviewAdmission, TranslationAssessment, TranslationProgress,
        steps::{ReviewWork, SubmitLearningTranslation},
    },
    platform::hash_json,
    state::AppState,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, header},
};
use chrono::Utc;
use serde::Serialize;
use sqlx::types::Json as DbJson;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClassTranslationReceipt {
    work: super::model::ClassWork,
    question: LearningTranslationQuestion,
}

pub(super) async fn progress(tx: &mut Tx<'_>, work: Uuid, id: Uuid) -> Result<TranslationProgress> {
    let row = sqlx::query_scalar::<_, DbJson<TranslationProgress>>(
        "SELECT progress FROM class_translation_progress WHERE question_id=$1 AND work_id=$2",
    )
    .bind(id)
    .bind(work)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(row.map(|p| p.0).unwrap_or_default())
}

struct Question<'a> {
    state: &'a AppState,
    auth: &'a AuthUser,
    work: Uuid,
    id: Uuid,
    v2: bool,
    remedy: bool,
}

enum Event {
    Request(SubmitLearningTranslation),
    Reviewed(Uuid, Option<TranslationAssessment>, chrono::NaiveDate),
}

impl Question<'_> {
    async fn update(
        &self,
        event: Event,
    ) -> Result<Option<(ReviewWork, Option<ReviewAdmission<'_>>, chrono::NaiveDate)>> {
        let (mut tx, task, work, day) = practice::begin_submission(
            self.state,
            self.auth,
            self.work,
            self.v2,
            matches!(&event, Event::Reviewed(..)),
        )
        .await?;
        let mut progress = progress(&mut tx, self.work, self.id).await?;
        let v2 = task.assignment_version == 2;
        let reviewed = v2 && matches!(&event, Event::Reviewed(..));
        let closed = task.ended_at.is_some() || (v2 && task.expired(day));
        let already_graded = v2 && !self.remedy && progress.assignment_grade(false).is_some();
        let now = Utc::now();
        match &event {
            Event::Request(input) if !progress.register(input)? => return Ok(None),
            Event::Reviewed(id, ..) if !progress.review_is_live(*id, now) => return Ok(None),
            _ => {}
        }
        let g = if closed {
            let Event::Reviewed(..) = &event else {
                return Err(changed());
            };
            // The review ID, question and work were all registered before
            // closure. No other exercise may receive this late result.
            let mut g: super::sources::Goal = sqlx::query_as(
                "SELECT g.* FROM class_translation_progress p
                JOIN class_goals g ON g.id=p.goal_id JOIN class_works w ON w.id=p.work_id
                JOIN class_tasks t ON t.id=g.task_id AND t.id=w.task_id
                JOIN teacher_profiles tp ON tp.user_id=t.teacher_id AND tp.verified
                WHERE p.work_id=$1 AND p.question_id=$2 AND w.closed_progress IS NULL AND g.profile=w.profile
                  AND check_in_owner_enabled(t.teacher_id)
                  AND EXISTS(SELECT FROM class_source_access s WHERE s.task_id=t.id AND s.available AND s.wordlist_id=ANY(g.sources))
                  AND EXISTS(SELECT FROM learning_source.current_publications cp WHERE cp.entry_id=g.entry_id
                     AND cp.teaching_eligible AND cp.wordlist_archive_generation=g.archive_generation)",
            )
            .bind(self.work)
            .bind(self.id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(changed)?;
            if self.remedy {
                g.exercise=sqlx::query_scalar("SELECT exercise FROM class_remedies WHERE work_id=$1 AND id=$2 AND answered_at IS NULL")
                    .bind(self.work).bind(self.id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(changed)?;
            }
            g
        } else if self.remedy {
            remedies::goal(&mut tx, &task, &work, self.id, false).await?
        } else if already_graded {
            // The first answer may already have exhausted the daily quota.
            // Feedback can only address its own authorized, frozen goal.
            let goal:Uuid=sqlx::query_scalar("SELECT p.goal_id FROM class_translation_progress p JOIN class_answers a
                ON a.work_id=p.work_id AND a.goal_id=p.goal_id WHERE p.work_id=$1 AND p.question_id=$2")
                .bind(self.work).bind(self.id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(changed)?;
            let g = practice::candidate(&mut tx, &task, work.id, Some(goal))
                .await?
                .ok_or_else(changed)?;
            if practice::question_id(work.id, &task, &g, day)? != self.id {
                return Err(changed());
            }
            g
        } else {
            practice::current_goal(&mut tx, &task, &work, day, self.id).await?
        };
        let day = match &event {
            Event::Reviewed(_, _, accepted) if v2 => *accepted,
            _ => day,
        };
        let example = g.exercise.answer.translation.as_ref().ok_or_else(changed)?;
        let review = match event {
            Event::Request(input) => progress.apply(input, example, now)?,
            Event::Reviewed(_, result, _) => {
                progress.settle_assignment_review(result, closed);
                None
            }
        };
        let admission = match (&review, &self.state.translation_reviewer) {
            (Some(_), Some(reviewer)) => Some(reviewer.admit(self.state, self.auth.subject).await?),
            _ => None,
        };
        sqlx::query("INSERT INTO class_translation_progress(question_id,work_id,goal_id,progress) VALUES($1,$2,$3,$4)
            ON CONFLICT(question_id) DO UPDATE SET progress=excluded.progress")
            .bind(self.id).bind(self.work).bind(g.id).bind(DbJson(&progress))
            .execute(&mut *tx).await.map_err(AppError::internal)?;
        let grade = if task.assignment_version == 2 {
            progress.assignment_grade(self.remedy)
        } else {
            progress.class_grade()
        };
        if !already_graded && let Some((correct, graded)) = grade {
            if self.remedy {
                remedies::record(
                    &mut tx,
                    work.id,
                    self.id,
                    Uuid::now_v7(),
                    &hash_json(&progress)?,
                    correct,
                    graded,
                )
                .await?;
            } else {
                practice::save_answer(
                    &mut tx,
                    self.state,
                    self.auth,
                    &task,
                    &work,
                    &g,
                    practice::AnswerRecord {
                        key: Uuid::now_v7(),
                        hash: hash_json(&progress)?,
                        day,
                        kind: "translation",
                        correct,
                        graded,
                        skipped: false,
                        reviewed,
                    },
                )
                .await?;
            }
        }
        if v2 && !reviewed && today(&mut tx).await? != day {
            return Err(changed());
        }
        tx.commit().await.map_err(AppError::internal)?;
        Ok(review.map(|work| (work, admission, day)))
    }

    async fn receipt(&self) -> Result<ClassTranslationReceipt> {
        let (mut tx, task, work, day) =
            practice::begin_answer(self.state, self.auth, self.work, self.v2).await?;
        let stored = sqlx::query_as::<_, (Uuid, DbJson<TranslationProgress>)>(
            "SELECT goal_id,progress FROM class_translation_progress WHERE question_id=$1 AND work_id=$2",
        ).bind(self.id).bind(self.work).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        let (g, progress) = if self.remedy {
            let g = remedies::goal(&mut tx, &task, &work, self.id, true).await?;
            (g, stored.map(|(_, p)| p.0).unwrap_or_default())
        } else if let Some((goal, DbJson(progress))) = stored {
            let g = if progress.class_grade().is_some()
                || (task.assignment_version == 2 && progress.assignment_grade(false).is_some())
            {
                practice::candidate(&mut tx, &task, work.id, Some(goal))
                    .await?
                    .ok_or_else(changed)?
            } else {
                practice::current_goal(&mut tx, &task, &work, day, self.id).await?
            };
            // Completed translations survive retries, but a correction has
            // its own identity and must never replay as the original prompt.
            if task.assignment_version == 2
                && practice::question_id(work.id, &task, &g, day)? != self.id
            {
                return Err(changed());
            }
            (g, progress)
        } else {
            (
                practice::current_goal(&mut tx, &task, &work, day, self.id).await?,
                TranslationProgress::default(),
            )
        };
        let example = g.exercise.answer.translation.as_ref().ok_or_else(changed)?;
        let question = progress.view(example, Utc::now());
        tx.commit().await.map_err(AppError::internal)?;
        Ok(ClassTranslationReceipt { work, question })
    }
}

fn private(receipt: ClassTranslationReceipt) -> (HeaderMap, Json<ClassTranslationReceipt>) {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    (headers, Json(receipt))
}

#[utoipa::path(get,path="/api/v1/me/class-tasks/{work_id}/questions/{question_id}/translation",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("question_id"=Uuid,Path)), responses((status=200,body=ClassTranslationReceipt),(status=401),(status=403),(status=404),(status=409)))]
pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<ClassTranslationReceipt>)> {
    Ok(private(
        Question {
            state: &state,
            auth: &auth,
            work,
            id,
            v2: assignment_v2(&headers),
            remedy: false,
        }
        .receipt()
        .await?,
    ))
}

#[utoipa::path(post,path="/api/v1/me/class-tasks/{work_id}/questions/{question_id}/translation",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("question_id"=Uuid,Path)),request_body=SubmitLearningTranslation, responses((status=200,body=ClassTranslationReceipt),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422),(status=503)))]
pub(crate) async fn submit(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(mut input): ApiJson<SubmitLearningTranslation>,
) -> Result<(HeaderMap, Json<ClassTranslationReceipt>)> {
    input.validate()?;
    let handle = Question {
        state: &state,
        auth: &auth,
        work,
        id,
        v2: assignment_v2(&headers),
        remedy: false,
    };
    process(handle, input).await
}

async fn process(
    handle: Question<'_>,
    input: SubmitLearningTranslation,
) -> Result<(HeaderMap, Json<ClassTranslationReceipt>)> {
    let state = handle.state;
    if let Some((review, admission, day)) = handle.update(Event::Request(input)).await? {
        let result = if let (Some(reviewer), Some(token)) = (&state.translation_reviewer, admission)
        {
            reviewer
                .assess(token, &review.example, &review.answer)
                .await
        } else {
            None
        };
        handle
            .update(Event::Reviewed(review.id, result, day))
            .await?;
    }
    Ok(private(handle.receipt().await?))
}

#[utoipa::path(get,path="/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/translation",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("remedy_id"=Uuid,Path)), responses((status=200,body=ClassTranslationReceipt),(status=401),(status=403),(status=404),(status=409)))]
pub(crate) async fn get_remedy(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<ClassTranslationReceipt>)> {
    Ok(private(
        Question {
            state: &state,
            auth: &auth,
            work,
            id,
            v2: assignment_v2(&headers),
            remedy: true,
        }
        .receipt()
        .await?,
    ))
}

#[utoipa::path(post,path="/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/translation",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("remedy_id"=Uuid,Path)),request_body=SubmitLearningTranslation, responses((status=200,body=ClassTranslationReceipt),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422),(status=503)))]
pub(crate) async fn submit_remedy(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(mut input): ApiJson<SubmitLearningTranslation>,
) -> Result<(HeaderMap, Json<ClassTranslationReceipt>)> {
    input.validate()?;
    let handle = Question {
        state: &state,
        auth: &auth,
        work,
        id,
        v2: assignment_v2(&headers),
        remedy: true,
    };
    process(handle, input).await
}
