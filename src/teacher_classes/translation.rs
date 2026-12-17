//! Translation retains the shared review state machine but settles only class progress.
use super::{common::*, practice};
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
}

enum Event {
    Request(SubmitLearningTranslation),
    Reviewed(Uuid, Option<TranslationAssessment>),
}

impl Question<'_> {
    async fn update(
        &self,
        event: Event,
    ) -> Result<Option<(ReviewWork, Option<ReviewAdmission<'_>>)>> {
        let (mut tx, task, work, day) =
            practice::begin_answer(self.state, self.auth, self.work).await?;
        let mut progress = progress(&mut tx, self.work, self.id).await?;
        let now = Utc::now();
        match &event {
            Event::Request(input) if !progress.register(input)? => return Ok(None),
            Event::Reviewed(id, _) if !progress.review_is_live(*id, now) => return Ok(None),
            _ => {}
        }
        let g = practice::current_goal(&mut tx, &task, &work, day, self.id).await?;
        let example = g.exercise.answer.translation.as_ref().ok_or_else(changed)?;
        let review = match event {
            Event::Request(input) => progress.apply(input, example, now)?,
            Event::Reviewed(_, result) => {
                progress.accept_review(result);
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
        if let Some((correct, graded)) = progress.class_grade() {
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
                },
            )
            .await?;
        }
        tx.commit().await.map_err(AppError::internal)?;
        Ok(review.map(|work| (work, admission)))
    }

    async fn receipt(&self) -> Result<ClassTranslationReceipt> {
        let (mut tx, task, work, day) =
            practice::begin_answer(self.state, self.auth, self.work).await?;
        let stored = sqlx::query_as::<_, (Uuid, DbJson<TranslationProgress>)>(
            "SELECT goal_id,progress FROM class_translation_progress WHERE question_id=$1 AND work_id=$2",
        ).bind(self.id).bind(self.work).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        let (g, progress) = if let Some((goal, DbJson(progress))) = stored {
            let g = if progress.class_grade().is_some() {
                practice::candidate(&mut tx, &task, work.id, Some(goal))
                    .await?
                    .ok_or_else(changed)?
            } else {
                practice::current_goal(&mut tx, &task, &work, day, self.id).await?
            };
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
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<ClassTranslationReceipt>)> {
    Ok(private(
        Question {
            state: &state,
            auth: &auth,
            work,
            id,
        }
        .receipt()
        .await?,
    ))
}

#[utoipa::path(post,path="/api/v1/me/class-tasks/{work_id}/questions/{question_id}/translation",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("question_id"=Uuid,Path)),request_body=SubmitLearningTranslation, responses((status=200,body=ClassTranslationReceipt),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422),(status=503)))]
pub(crate) async fn submit(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(mut input): ApiJson<SubmitLearningTranslation>,
) -> Result<(HeaderMap, Json<ClassTranslationReceipt>)> {
    input.validate()?;
    let handle = Question {
        state: &state,
        auth: &auth,
        work,
        id,
    };
    if let Some((review, admission)) = handle.update(Event::Request(input)).await? {
        let result = if let (Some(reviewer), Some(token)) = (&state.translation_reviewer, admission)
        {
            reviewer
                .assess(token, &review.example, &review.answer)
                .await
        } else {
            None
        };
        handle.update(Event::Reviewed(review.id, result)).await?;
    }
    Ok(private(handle.receipt().await?))
}
