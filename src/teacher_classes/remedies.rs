//! Class corrections have their own question IDs and receipts. A signed playback
//! is scoped to a single question, even when two prompts use the same recording.
use super::{
    common::*,
    handler::assignment_v2,
    model::*,
    practice,
    reports::Task,
    sources::{Exercise, Goal},
};
use crate::{
    api::{ApiJson, ApiPath},
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{
        audio::{self, LearningAudioAccent, LearningAudioSelection, LearningQuestionAudio},
        skills::{custom, remedies::RequestRemedy},
    },
    lexicon::dto::Dialect,
    platform::hash_json,
    state::AppState,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, header},
    routing::{get, post},
};
use serde::Serialize;
use sqlx::types::Json as DbJson;
use utoipa::ToSchema;
use uuid::Uuid;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/me/class-tasks/{work_id}/remedies/next", post(next))
        .route(
            "/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/answers",
            post(submit),
        )
        .route(
            "/api/v1/me/class-tasks/{work_id}/questions/{question_id}/dictation/audio",
            get(dictation_audio),
        )
        .route(
            "/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/audio",
            get(remedy_audio),
        )
        .route(
            "/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/translation",
            get(super::translation::get_remedy).post(super::translation::submit_remedy),
        )
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("private, no-store"),
                );
                response
            },
        ))
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClassRemedy {
    status: String,
    #[schema(required = true)]
    remedy_id: Option<Uuid>,
    #[schema(required = true)]
    question: Option<ClassExercise>,
}

fn window(task: &Task, work: &ClassWork) -> Result<()> {
    if task.assignment_version != 2
        || task.ended_at.is_some()
        || (work.status == "completed" && work.remedy_days_left.is_none())
        || matches!(
            work.status.as_str(),
            "partial" | "expired" | "ended" | "scheduled"
        )
    {
        return Err(changed());
    }
    Ok(())
}

/// Validate the parent against *current* grants before using its private, saved
/// options. The goal ID never comes from a client or from another execution.
pub(super) async fn goal(
    tx: &mut Tx<'_>,
    task: &Task,
    work: &ClassWork,
    id: Uuid,
    receipt: bool,
) -> Result<Goal> {
    window(task, work)?;
    let (goal, exercise): (Uuid, DbJson<Exercise>) = sqlx::query_as(
        "SELECT a.goal_id,r.exercise FROM class_remedies r JOIN class_answers a ON a.id=r.answer_id
         WHERE r.id=$1 AND r.work_id=$2 AND ($3 OR r.answered_at IS NULL)",
    )
    .bind(id)
    .bind(work.id)
    .bind(receipt)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(changed)?;
    let mut g = practice::candidate(tx, task, work.id, Some(goal))
        .await?
        .ok_or_else(changed)?;
    g.exercise = exercise;
    Ok(g)
}

#[derive(sqlx::FromRow)]
struct Target {
    answer_id: Uuid,
    goal_id: Uuid,
    prior: i64,
    spaced: bool,
}

async fn issue(tx: &mut Tx<'_>, task: &Task, work: &ClassWork, key: Uuid) -> Result<ClassRemedy> {
    let previous = sqlx::query_as::<_, (Uuid, bool, Uuid, Uuid)>(
        "SELECT r.id,r.answered_at IS NOT NULL,r.issue_key,a.goal_id
         FROM class_remedies r JOIN class_answers a ON r.answer_id=a.id
         WHERE r.work_id=$1 AND (r.issue_key=$2 OR r.answered_at IS NULL)
         ORDER BY r.issue_key=$2 DESC LIMIT 1",
    )
    .bind(work.id)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if let Some((id, done, original, goal_id)) = previous {
        if done
            || original == key
            || practice::candidate(tx, task, work.id, Some(goal_id))
                .await?
                .is_some()
        {
            let g = goal(tx, task, work, id, done).await?;
            if done {
                return Ok(ClassRemedy {
                    status: "answered".into(),
                    remedy_id: Some(id),
                    question: None,
                });
            }
            return show(tx, work.id, id, &g).await;
        }
        // A new request may retire an unanswerable prompt. Only its unused
        // playback grant is cascaded. Never overwrite a submitted correction.
        sqlx::query(
            "DELETE FROM class_remedies WHERE id=$1 AND work_id=$2 AND answered_at IS NULL",
        )
        .bind(id)
        .bind(work.id)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    // Count both completed first tries and corrections on other words. A
    // subsequent failed correction restarts the spacing interval.
    let targets:Vec<Target>=sqlx::query_as(
        "WITH events AS MATERIALIZED (
            SELECT DISTINCT ON (word) word,at FROM (
                SELECT coalesce(g.entry_id,g.id) word,a.accepted_at AS at FROM class_answers a
                JOIN class_goals g ON g.id=a.goal_id WHERE a.work_id=$1
                UNION ALL
                SELECT coalesce(g.entry_id,g.id),r.answered_at FROM class_remedies r
                JOIN class_answers a ON a.id=r.answer_id JOIN class_goals g ON g.id=a.goal_id
                WHERE r.work_id=$1 AND r.answered_at IS NOT NULL
            ) all_events ORDER BY word,at DESC
         ), recent AS MATERIALIZED (SELECT * FROM events ORDER BY at DESC LIMIT 4)
         SELECT e.answer_id,e.goal_id,e.prior,
               (clock_timestamp()>=e.last_try+interval '10 minutes' OR
                (SELECT count(*) FROM recent WHERE word<>coalesce(g.entry_id,g.id) AND at>e.last_try)>=3) spaced
         FROM class_remedy_targets e JOIN class_goals g ON g.id=e.goal_id
         JOIN class_available_goals live ON live.work_id=e.work_id AND live.goal_id=e.goal_id
         WHERE e.work_id=$1 ORDER BY e.prior,e.accepted_at,e.answer_id")
        .bind(work.id).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let mut waiting = false;
    for t in targets {
        if !t.spaced {
            waiting = true;
            continue;
        }
        let Some(mut g) = practice::candidate(tx, task, work.id, Some(t.goal_id)).await? else {
            continue;
        };
        let id = Uuid::now_v7();
        custom::shuffle(&mut g.exercise.answer);
        crate::learning_tasks::translation::rotate_remedy(&mut g.exercise.answer, t.prior as usize);
        sqlx::query("INSERT INTO class_remedies(id,work_id,answer_id,attempt,issue_key,exercise) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(id).bind(work.id).bind(t.answer_id).bind((t.prior+1) as i16).bind(key).bind(&g.exercise)
            .execute(&mut **tx).await.map_err(AppError::internal)?;
        return show(tx, work.id, id, &g).await;
    }
    Ok(ClassRemedy {
        status: if waiting { "waiting" } else { "completed" }.into(),
        remedy_id: None,
        question: None,
    })
}

async fn show(tx: &mut Tx<'_>, work: Uuid, id: Uuid, g: &Goal) -> Result<ClassRemedy> {
    let q = practice::exercise_view(
        tx,
        g,
        work,
        id,
        true,
        g.exercise.answer.follow_along.as_ref().map(|_| false),
    )
    .await?;
    Ok(ClassRemedy {
        status: "ready".into(),
        remedy_id: Some(id),
        question: Some(q),
    })
}

#[utoipa::path(post,path="/api/v1/me/class-tasks/{work_id}/remedies/next",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path)),request_body=RequestRemedy,responses((status=200,body=ClassRemedy),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub(crate) async fn next(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(work_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<RequestRemedy>,
) -> Result<Json<ClassRemedy>> {
    let (mut tx, task, work, day) =
        practice::begin_answer(&state, &auth, work_id, assignment_v2(&headers)).await?;
    window(&task, &work)?;
    let receipt = issue(&mut tx, &task, &work, request.idempotency_key).await?;
    if day != today(&mut tx).await? {
        return Err(changed());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(receipt))
}

pub(super) async fn record(
    tx: &mut Tx<'_>,
    work: Uuid,
    id: Uuid,
    key: Uuid,
    hash: &[u8],
    correct: bool,
    graded: bool,
) -> Result<()> {
    let saved=sqlx::query(
        "UPDATE class_remedies SET answered_at=clock_timestamp(),answer_key=$3,answer_hash=$4,correct=$5,graded=$6
         WHERE work_id=$1 AND id=$2 AND answered_at IS NULL AND NOT EXISTS (
             SELECT FROM class_remedies prior WHERE prior.work_id=$1 AND prior.answer_key=$3)")
        .bind(work).bind(id).bind(key).bind(hash).bind(correct).bind(graded)
        .execute(&mut **tx).await.map_err(AppError::internal)?;
    if saved.rows_affected() != 1 {
        return Err(changed());
    }
    Ok(())
}

#[utoipa::path(post,path="/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/answers",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("remedy_id"=Uuid,Path)),request_body=ClassResponse,responses((status=200,body=ClassAnswer),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub(crate) async fn submit(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((work_id, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<ClassResponse>,
) -> Result<Json<ClassAnswer>> {
    if input.question_id != id {
        return Err(changed());
    }
    let (mut tx, task, work, day) =
        practice::begin_answer(&state, &auth, work_id, assignment_v2(&headers)).await?;
    let g = goal(&mut tx, &task, &work, id, true).await?;
    let hash = hash_json(&input)?;
    let prior=sqlx::query_as::<_,(Uuid,Vec<u8>,bool,bool)>(
        "SELECT answer_key,answer_hash,correct,graded FROM class_remedies WHERE work_id=$1 AND id=$2 AND answered_at IS NOT NULL")
        .bind(work_id).bind(id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
    let (correct, graded) = if let Some((key, saved, correct, graded)) = prior {
        if key != input.idempotency_key || saved != hash {
            return Err(changed());
        }
        (correct, graded)
    } else {
        let (_, correct, graded) = practice::grade(&mut tx, &task, &work, &g, &input, true).await?;
        record(
            &mut tx,
            work.id,
            id,
            input.idempotency_key,
            &hash,
            correct,
            graded,
        )
        .await?;
        (correct, graded)
    };
    if day != today(&mut tx).await? {
        return Err(changed());
    }
    let receipt = practice::result(&g, true, correct, graded, Some(false))?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(receipt))
}

#[utoipa::path(get,path="/api/v1/me/class-tasks/{work_id}/questions/{question_id}/dictation/audio",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("question_id"=Uuid,Path)),responses((status=200,body=LearningQuestionAudio),(status=400),(status=401),(status=403),(status=404),(status=409),(status=503)))]
pub(crate) async fn dictation_audio(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
) -> Result<Json<LearningQuestionAudio>> {
    playback(&state, &auth, assignment_v2(&headers), work, id, false)
        .await
        .map(Json)
}
#[utoipa::path(get,path="/api/v1/me/class-tasks/{work_id}/remedies/{remedy_id}/audio",tag="teacher-classes",security(("bearer_auth"=[])),params(("work_id"=Uuid,Path),("remedy_id"=Uuid,Path)),responses((status=200,body=LearningQuestionAudio),(status=400),(status=401),(status=403),(status=404),(status=409),(status=503)))]
pub(crate) async fn remedy_audio(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath((work, id)): ApiPath<(Uuid, Uuid)>,
) -> Result<Json<LearningQuestionAudio>> {
    playback(&state, &auth, assignment_v2(&headers), work, id, true)
        .await
        .map(Json)
}
async fn playback(
    state: &AppState,
    auth: &AuthUser,
    v2: bool,
    work_id: Uuid,
    id: Uuid,
    remedy: bool,
) -> Result<LearningQuestionAudio> {
    let (mut tx, task, work, day) = practice::begin_answer(state, auth, work_id, v2).await?;
    if task.assignment_version != 2 {
        return Err(changed());
    }
    let g = if remedy {
        goal(&mut tx, &task, &work, id, false).await?
    } else {
        practice::current_goal(&mut tx, &task, &work, day, id).await?
    };
    let clip = g.exercise.answer.dictation.as_ref().ok_or_else(changed)?;
    let publication_id = g.exercise.publication_id.ok_or_else(changed)?;
    let (accent_group, source_dialect) = match clip.accent.as_str() {
        "uk" => (LearningAudioAccent::Uk, Dialect::Uk),
        "us" => (LearningAudioAccent::Us, Dialect::Us),
        _ => return Err(changed()),
    };
    let (key,locale):(String,String)=sqlx::query_as("SELECT object_key,locale FROM lexicon.audio_assets a JOIN learning_dictation_materials m ON m.asset_id=a.id
         WHERE a.id=$1 AND a.reclamation_started_at IS NULL AND m.id=$2 AND m.enabled FOR SHARE")
        .bind(clip.asset_id).bind(clip.material_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(changed)?;
    let (url, expires_at) = audio::sign(state, &key).await?;
    if today(&mut tx).await? != day {
        return Err(changed());
    }
    sqlx::query("INSERT INTO class_dictation_playbacks(question_id,work_id,goal_id,remedy_id) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
        .bind(id).bind(work.id).bind(g.id).bind(remedy.then_some(id)).execute(&mut *tx).await.map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(LearningQuestionAudio {
        readings: vec![],
        phonetic: None,
        policy_version: "dictation_v1".into(),
        occurrence: 1,
        audio: Some(LearningAudioSelection {
            publication_id,
            target_id: clip.sentence_id,
            asset_id: clip.asset_id,
            locale,
            accent_group,
            source_dialect,
            effective_rank: 1,
            candidate_count: 1,
            url,
            expires_at,
        }),
    })
}
