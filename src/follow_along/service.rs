use super::{dto::*, source};
use crate::{
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    learning_tasks::{
        follow_along as task_speech,
        repository::{Tx, begin, conflict, learner},
    },
    speech::follow_along::{ASSESSMENT_VERSION, AssessmentOutcome},
    state::AppState,
};
use axum::body::Bytes;
use deadpool_redis::redis::Script;
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Run {
    id: Uuid,
    wordlist_id: Uuid,
    public_generation: Option<i64>,
    completed: bool,
}

async fn begin_run<'a>(
    state: &'a AppState,
    auth: &AuthUser,
    id: Uuid,
) -> Result<(Tx<'a>, Run), AppError> {
    let wordlist: Uuid =
        sqlx::query_scalar("SELECT wordlist_id FROM follow_along_runs WHERE id=$1 AND user_id=$2")
            .bind(id)
            .bind(auth.subject)
            .fetch_optional(&state.pool)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(run_missing)?;
    let mut tx = begin(&state.pool, auth, &[wordlist]).await?;
    let run = lock_run(&mut tx, auth, id).await?;
    Ok((tx, run))
}

async fn lock_run(tx: &mut Tx<'_>, auth: &AuthUser, id: Uuid) -> Result<Run, AppError> {
    sqlx::query_as(
        "SELECT id,wordlist_id,public_generation,completed FROM follow_along_runs
         WHERE id=$1 AND user_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(auth.subject)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(run_missing)
}

fn run_missing() -> AppError {
    AppError::not_found("跟读轮次不存在")
}

pub(crate) fn changed() -> AppError {
    conflict("跟读题目已改变，请查看本轮进度")
}

fn unavailable() -> AppError {
    AppError::conflict(ErrorCode::LearningRunUnavailable, None, "跟读题目已不可用")
}

fn service_disabled() -> AppError {
    AppError::unavailable(ErrorCode::SpeechProviderUnavailable, "语音评测暂不可用")
}

async fn current_question(
    tx: &mut Tx<'_>,
    run: &Run,
) -> Result<Option<source::Question>, AppError> {
    if run.completed {
        return Ok(None);
    }
    sqlx::query_as(
        "SELECT id,position,entry_id,membership_id,publication_id,form_id,asset_id,snapshot
         FROM follow_along_questions WHERE run_id=$1 AND disposition IS NULL ORDER BY position LIMIT 1",
    )
    .bind(run.id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)
}

async fn require_current(
    tx: &mut Tx<'_>,
    run: &Run,
    id: Uuid,
) -> Result<source::Question, AppError> {
    current_question(tx, run)
        .await?
        .filter(|q| q.id == id)
        .ok_or_else(changed)
}

async fn check_source(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    run: &Run,
    q: &source::Question,
) -> Result<Option<String>, AppError> {
    source::audio_key(tx, auth.subject, run.wordlist_id, run.public_generation, q).await
}

#[derive(sqlx::FromRow)]
struct Count {
    total: i32,
    confirmed: i32,
    uncertain: i32,
    skipped: i32,
    unavailable: i32,
}

async fn view(tx: &mut Tx<'_>, auth: &AuthUser, run: Run) -> Result<FollowAlongRun, AppError> {
    let count: Count = sqlx::query_as(
        "SELECT count(*)::int total,
         count(*) FILTER (WHERE disposition='confirmed')::int confirmed,
         count(*) FILTER (WHERE disposition='uncertain')::int uncertain,
         count(*) FILTER (WHERE disposition='skipped')::int skipped,
         count(*) FILTER (WHERE disposition='unpracticed')::int unavailable
         FROM follow_along_questions WHERE run_id=$1",
    )
    .bind(run.id)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let attempted = count.confirmed + count.uncertain + count.skipped;
    let current_question = match current_question(tx, &run).await? {
        Some(q) => {
            let content_available = check_source(tx, auth, &run, &q).await?.is_some();
            Some(q.view(content_available))
        }
        None => None,
    };
    Ok(FollowAlongRun {
        id: run.id,
        wordlist_id: run.wordlist_id,
        state: if run.completed {
            FollowAlongRunState::Completed
        } else {
            FollowAlongRunState::Active
        },
        total_count: count.total,
        handled_count: attempted + count.unavailable,
        confirmed_count: count.confirmed,
        uncertain_count: count.uncertain,
        skipped_count: count.skipped,
        unpracticed_count: if run.completed {
            count.total - attempted
        } else {
            count.unavailable
        },
        current_question,
    })
}

fn unavailable_list() -> AppError {
    AppError::not_found("词表不存在")
}

async fn locale(tx: &mut Tx<'_>, auth: &AuthUser) -> Result<(FollowAlongLocale, String), AppError> {
    let settings = learner(tx, auth).await?;
    Ok((
        if settings.english_variant == "BrE" {
            FollowAlongLocale::EnGb
        } else {
            FollowAlongLocale::EnUs
        },
        settings.cefr_level,
    ))
}

async fn preview_locale(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    wordlist: Uuid,
) -> Result<(FollowAlongLocale, String), AppError> {
    let locale = locale(tx, auth).await?;
    source::list_generation(tx, auth.subject, wordlist, false)
        .await?
        .ok_or_else(unavailable_list)?;
    Ok(locale)
}

pub async fn entry(
    state: &AppState,
    auth: &AuthUser,
    wordlist: Uuid,
    include_readiness: bool,
) -> Result<FollowAlongEntry, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    preview_locale(&mut tx, auth, wordlist).await?;
    let available = state.follow_along_speech.is_some()
        || (include_readiness
            && sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM follow_along_runs
                            WHERE user_id=$1 AND wordlist_id=$2 AND NOT completed)",
            )
            .bind(auth.subject)
            .bind(wordlist)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?);
    tx.commit().await.map_err(AppError::internal)?;
    Ok(FollowAlongEntry { available })
}

pub async fn availability(
    state: &AppState,
    auth: &AuthUser,
    wordlist: Uuid,
    include_readiness: bool,
) -> Result<FollowAlongAvailability, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let (locale, level) = preview_locale(&mut tx, auth, wordlist).await?;
    let available = state.follow_along_speech.is_some();
    let active: Option<(i32, sqlx::types::Json<FollowAlongLocale>)> =
        if available || include_readiness {
            sqlx::query_as(
                "SELECT count(*) OVER ()::int, q.snapshot->'locale'
             FROM follow_along_runs r JOIN follow_along_questions q ON q.run_id=r.id
             WHERE r.user_id=$1 AND r.wordlist_id=$2 AND NOT r.completed
             ORDER BY q.position LIMIT 1",
            )
            .bind(auth.subject)
            .bind(wordlist)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::internal)?
        } else {
            None
        };
    let eligible_count = match (available, &active) {
        (false, _) => 0,
        (true, Some((count, _))) => *count,
        (true, None) => source::candidates(&mut tx, wordlist, locale, &level, None)
            .await?
            .len() as i32,
    };
    let readiness = include_readiness.then_some(match active {
        Some((_, sqlx::types::Json(locale))) => FollowAlongReadiness::Resume { locale },
        None if !available => FollowAlongReadiness::Unavailable,
        None if eligible_count > 0 => FollowAlongReadiness::Start { locale },
        None => FollowAlongReadiness::Empty { locale },
    });
    // Recheck access after projecting without account or wordlist writer locks.
    preview_locale(&mut tx, auth, wordlist).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(FollowAlongAvailability {
        available,
        eligible_count,
        readiness,
    })
}

pub async fn start(
    state: &AppState,
    auth: &AuthUser,
    wordlist: Uuid,
    operation: Uuid,
) -> Result<FollowAlongRun, AppError> {
    let mut tx = begin(&state.pool, auth, &[wordlist]).await?;
    let generation = source::list_generation(&mut tx, auth.subject, wordlist, true)
        .await?
        .ok_or_else(unavailable_list)?;
    let replay: Option<Uuid> = sqlx::query_scalar(
        "SELECT run_id FROM follow_along_start_operations WHERE user_id=$1 AND wordlist_id=$2 AND operation_id=$3",
    )
    .bind(auth.subject)
    .bind(wordlist)
    .bind(operation)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if let Some(id) = replay {
        let run = lock_run(&mut tx, auth, id).await?;
        let response = view(&mut tx, auth, run).await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(response);
    }

    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM follow_along_runs WHERE user_id=$1 AND wordlist_id=$2 AND NOT completed",
    )
    .bind(auth.subject)
    .bind(wordlist)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let run = if let Some(id) = existing {
        lock_run(&mut tx, auth, id).await?
    } else {
        if state.follow_along_speech.is_none() {
            return Err(service_disabled());
        }
        let (locale, level) = locale(&mut tx, auth).await?;
        let after = source::resume_position(&mut tx, auth.subject, wordlist, generation).await?;
        let candidates = source::candidates(&mut tx, wordlist, locale, &level, Some(after)).await?;
        if candidates.is_empty() {
            return Err(AppError::conflict(
                ErrorCode::LearningInsufficientQuestions,
                None,
                "词表暂无适合跟读的正式示范音频",
            ));
        }
        let run = Run {
            id: Uuid::now_v7(),
            wordlist_id: wordlist,
            public_generation: generation,
            completed: false,
        };
        sqlx::query("INSERT INTO follow_along_runs(id,user_id,wordlist_id,public_generation) VALUES ($1,$2,$3,$4)")
            .bind(run.id)
            .bind(auth.subject)
            .bind(wordlist)
            .bind(generation)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        for question in candidates {
            source::insert(&mut tx, run.id, question).await?;
        }
        run
    };
    sqlx::query("INSERT INTO follow_along_start_operations(user_id,wordlist_id,operation_id,run_id) VALUES ($1,$2,$3,$4)")
        .bind(auth.subject)
        .bind(wordlist)
        .bind(operation)
        .bind(run.id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let response = view(&mut tx, auth, run).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(response)
}

pub async fn get(state: &AppState, auth: &AuthUser, id: Uuid) -> Result<FollowAlongRun, AppError> {
    let (mut tx, run) = begin_run(state, auth, id).await?;
    let response = view(&mut tx, auth, run).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(response)
}

pub async fn audio(
    state: &AppState,
    auth: &AuthUser,
    run_id: Uuid,
    question_id: Uuid,
) -> Result<FollowAlongAudio, AppError> {
    let (mut tx, run) = begin_run(state, auth, run_id).await?;
    let question = require_current(&mut tx, &run, question_id).await?;
    let key = check_source(&mut tx, auth, &run, &question)
        .await?
        .ok_or_else(unavailable)?;
    tx.commit().await.map_err(AppError::internal)?;
    let (url, expires_at) = crate::learning_tasks::audio::sign(state, &key).await?;
    Ok(FollowAlongAudio { url, expires_at })
}

#[derive(Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
enum OperationKind {
    Advance,
    Finish,
}

#[derive(sqlx::FromRow)]
struct RunOperation {
    kind: OperationKind,
    question_id: Option<Uuid>,
    attempt_id: Option<Uuid>,
}

pub async fn advance(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    request: FollowAlongAdvance,
) -> Result<FollowAlongRun, AppError> {
    change_run(
        state,
        auth,
        id,
        request.operation_id,
        RunOperation {
            kind: OperationKind::Advance,
            question_id: Some(request.question_id),
            attempt_id: request.attempt_id,
        },
    )
    .await
}

pub async fn finish(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    operation: Uuid,
) -> Result<FollowAlongRun, AppError> {
    change_run(
        state,
        auth,
        id,
        operation,
        RunOperation {
            kind: OperationKind::Finish,
            question_id: None,
            attempt_id: None,
        },
    )
    .await
}

async fn change_run(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    operation: Uuid,
    request: RunOperation,
) -> Result<FollowAlongRun, AppError> {
    let (mut tx, mut run) = begin_run(state, auth, id).await?;
    let previous: Option<RunOperation> = sqlx::query_as(
        "SELECT kind,question_id,attempt_id FROM follow_along_run_operations WHERE run_id=$1 AND operation_id=$2",
    )
    .bind(id)
    .bind(operation)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if let Some(previous) = previous {
        if previous.kind != request.kind
            || previous.question_id != request.question_id
            || previous.attempt_id != request.attempt_id
        {
            return Err(conflict("操作标识已用于另一项跟读操作"));
        }
    } else {
        let closed_question = if let Some(question_id) = request.question_id {
            let q = require_current(&mut tx, &run, question_id).await?;
            let available = check_source(&mut tx, auth, &run, &q).await?.is_some();
            let disposition = if !available {
                "unpracticed"
            } else if let Some(attempt_id) = request.attempt_id {
                match saved_attempt(&mut tx, question_id, attempt_id)
                    .await?
                    .and_then(|attempt| attempt.outcome)
                {
                    Some(FollowAlongOutcome::Confirmed) => "confirmed",
                    Some(FollowAlongOutcome::Uncertain) => "uncertain",
                    _ => return Err(conflict("该次录音尚无可提交的评测结果")),
                }
            } else {
                "skipped"
            };
            sqlx::query("UPDATE follow_along_questions SET disposition=$2 WHERE id=$1")
                .bind(question_id)
                .bind(disposition)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            Some(question_id)
        } else {
            current_question(&mut tx, &run).await?.map(|q| q.id)
        };
        if let Some(question_id) = closed_question {
            sqlx::query("UPDATE follow_along_attempts SET canceled=true,audio_digest=NULL WHERE question_id=$1 AND lease_id IS NOT NULL")
                .bind(question_id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        }
        if !run.completed
            && (request.kind == OperationKind::Finish
                || current_question(&mut tx, &run).await?.is_none())
        {
            sqlx::query("UPDATE follow_along_runs SET completed=true WHERE id=$1")
                .bind(run.id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            run.completed = true;
        }
        sqlx::query("INSERT INTO follow_along_run_operations(run_id,operation_id,kind,question_id,attempt_id) VALUES ($1,$2,$3,$4,$5)")
            .bind(run.id)
            .bind(operation)
            .bind(request.kind)
            .bind(request.question_id)
            .bind(request.attempt_id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
    }
    let response = view(&mut tx, auth, run).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(response)
}

#[derive(sqlx::FromRow)]
pub(crate) struct Attempt {
    lease_id: Option<Uuid>,
    audio_digest: Option<Vec<u8>>,
    pub(crate) canceled: bool,
    pub(crate) outcome: Option<FollowAlongOutcome>,
}

pub(crate) async fn saved_attempt(
    tx: &mut Tx<'_>,
    q: Uuid,
    id: Uuid,
) -> Result<Option<Attempt>, AppError> {
    sqlx::query_as(
        "SELECT lease_id,audio_digest,canceled,outcome
         FROM follow_along_attempts WHERE question_id=$1 AND id=$2",
    )
    .bind(q)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)
}

pub async fn cancel(
    state: &AppState,
    auth: &AuthUser,
    run_id: Uuid,
    q: Uuid,
    attempt: Uuid,
) -> Result<(), AppError> {
    let (mut tx, run) = begin_run(state, auth, run_id).await?;
    // Never erase an attempt after its question's disposition has been committed.
    require_current(&mut tx, &run, q).await?;
    cancel_attempt(&mut tx, q, attempt).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(())
}

async fn cancel_attempt(tx: &mut Tx<'_>, q: Uuid, attempt: Uuid) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO follow_along_attempts(question_id,id,canceled) VALUES ($1,$2,true)
         ON CONFLICT(question_id,id) DO UPDATE SET canceled=true,
         outcome=NULL, assessment_version=NULL, audio_digest=NULL",
    )
    .bind(q)
    .bind(attempt)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

pub(crate) async fn cancel_task(
    state: &AppState,
    auth: &AuthUser,
    path: AttemptPath,
) -> Result<(), AppError> {
    let (mut tx, run) = task_speech::begin_run(&state.pool, auth, path.run).await?;
    let q = task_speech::require_current(&mut tx, auth, &run, path.question).await?;
    task_speech::attach_attempt_parent(&mut tx, &q.question).await?;
    cancel_attempt(&mut tx, path.question, path.attempt).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(())
}

#[derive(Clone, Copy)]
pub struct AttemptPath {
    pub run: Uuid,
    pub question: Uuid,
    pub attempt: Uuid,
}

async fn reserve_assessment(state: &AppState, user: Uuid) -> Result<(), AppError> {
    // Bound the Redis wait because the caller holds the learner lock until the lease is claimed.
    let retry_after = tokio::time::timeout(Duration::from_secs(1), async {
        let mut redis = state.redis.get().await.map_err(|_| service_disabled())?;
        Script::new(
            "if tonumber(redis.call('GET', KEYS[1]) or '0') >= 30 then
               return math.max(redis.call('TTL', KEYS[1]), 1)
             end
             if redis.call('INCR', KEYS[1]) == 1 then redis.call('EXPIRE', KEYS[1], 60) end
             return 0",
        )
        .key(format!(
            "{}learning:follow_along:{user}",
            state.login_throttle_prefix
        ))
        .invoke_async::<u64>(&mut redis)
        .await
        .map_err(|_| service_disabled())
    })
    .await
    .map_err(|_| service_disabled())??;
    if retry_after > 0 {
        return Err(AppError::rate_limited(
            ErrorCode::SpeechRateLimited,
            "跟读评测过于频繁，请稍后重试",
        )
        .with_retry_after(retry_after));
    }
    Ok(())
}

pub async fn assess(
    state: AppState,
    auth: AuthUser,
    path: AttemptPath,
    wav: Bytes,
) -> Result<FollowAlongAssessment, AppError> {
    assess_in(state, auth, path, wav, AssessmentScope::Wordlist).await
}

pub(crate) async fn assess_task(
    state: AppState,
    auth: AuthUser,
    path: AttemptPath,
    wav: Bytes,
) -> Result<FollowAlongAssessment, AppError> {
    assess_in(state, auth, path, wav, AssessmentScope::PersonalTask).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssessmentScope {
    Wordlist,
    PersonalTask,
    ClassTask { v2: bool, remedy: bool },
}

pub(crate) async fn assess_class(
    state: AppState,
    auth: AuthUser,
    path: AttemptPath,
    wav: Bytes,
    v2: bool,
    remedy: bool,
) -> Result<FollowAlongAssessment, AppError> {
    assess_in(
        state,
        auth,
        path,
        wav,
        AssessmentScope::ClassTask { v2, remedy },
    )
    .await
}

async fn attach_class_parent(
    tx: &mut Tx<'_>,
    work: Uuid,
    q: &source::Question,
) -> Result<(), AppError> {
    sqlx::query("INSERT INTO follow_along_questions(id,class_work_id,position,entry_id,membership_id,publication_id,form_id,asset_id,snapshot)
      VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(id) DO NOTHING")
        .bind(q.id).bind(work).bind(q.position).bind(q.entry_id).bind(q.membership_id)
        .bind(q.publication_id).bind(q.form_id).bind(q.asset_id).bind(&q.snapshot)
        .execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}

pub(crate) async fn cancel_class(
    state: &AppState,
    auth: &AuthUser,
    path: AttemptPath,
    v2: bool,
    remedy: bool,
) -> Result<(), AppError> {
    let (mut tx, question, _) = crate::teacher_classes::practice::speech_attempt_context(
        state,
        auth,
        path.run,
        path.question,
        v2,
        remedy,
    )
    .await?;
    attach_class_parent(&mut tx, path.run, &question).await?;
    cancel_attempt(&mut tx, path.question, path.attempt).await?;
    tx.commit().await.map_err(AppError::internal)
}

async fn standalone_assessment_question(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    run: &Run,
    id: Uuid,
) -> Result<source::Question, AppError> {
    let question: source::Question = sqlx::query_as(
        "SELECT id,position,entry_id,membership_id,publication_id,form_id,asset_id,snapshot
         FROM follow_along_questions WHERE run_id=$1 AND id=$2",
    )
    .bind(run.id)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(changed)?;
    check_source(tx, auth, run, &question)
        .await?
        .ok_or_else(unavailable)?;
    Ok(question)
}

async fn assess_in(
    state: AppState,
    auth: AuthUser,
    path: AttemptPath,
    wav: Bytes,
    scope: AssessmentScope,
) -> Result<FollowAlongAssessment, AppError> {
    let (mut tx, question, standalone) = match scope {
        AssessmentScope::PersonalTask => {
            let (mut tx, run) = task_speech::begin_run(&state.pool, &auth, path.run).await?;
            let question = task_speech::require_current(&mut tx, &auth, &run, path.question)
                .await?
                .question;
            task_speech::attach_attempt_parent(&mut tx, &question).await?;
            (tx, question, None)
        }
        AssessmentScope::ClassTask { v2, remedy } => {
            let (mut tx, question, _) = crate::teacher_classes::practice::speech_attempt_context(
                &state,
                &auth,
                path.run,
                path.question,
                v2,
                remedy,
            )
            .await?;
            attach_class_parent(&mut tx, path.run, &question).await?;
            (tx, question, None)
        }
        AssessmentScope::Wordlist => {
            let (mut tx, run) = begin_run(&state, &auth, path.run).await?;
            let question =
                standalone_assessment_question(&mut tx, &auth, &run, path.question).await?;
            (tx, question, Some(run))
        }
    };
    let digest = Sha256::digest(&wav);
    if let Some(attempt) = saved_attempt(&mut tx, path.question, path.attempt).await? {
        if attempt.canceled {
            return Err(conflict("本次跟读评测已取消"));
        }
        if attempt.audio_digest.as_deref() != Some(digest.as_slice()) {
            return Err(AppError::conflict(
                ErrorCode::IdempotencyConflict,
                None,
                "本次跟读已经绑定另一段录音",
            ));
        }
        if let Some(outcome) = attempt.outcome {
            tx.commit().await.map_err(AppError::internal)?;
            return Ok(FollowAlongAssessment {
                attempt_id: path.attempt,
                outcome,
            });
        }
    }
    if let Some(run) = standalone {
        require_current(&mut tx, &run, path.question).await?;
    }
    // begin_run holds the learner's account lock across this check and claim.
    // A canceled call occupies its slot until its provider request has stopped.
    let occupied: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM follow_along_runs r
            JOIN follow_along_questions q ON q.run_id=r.id
            JOIN follow_along_attempts a ON a.question_id=q.id
            WHERE r.user_id=$1 AND a.lease_id IS NOT NULL AND a.lease_expires_at>clock_timestamp()
            UNION ALL
            SELECT 1 FROM learning_runs r
            JOIN learning_questions q ON q.run_id=r.id
            JOIN follow_along_questions parent ON parent.learning_question_id=q.id
            JOIN follow_along_attempts a ON a.question_id=parent.id
            WHERE r.user_id=$1 AND a.lease_id IS NOT NULL AND a.lease_expires_at>clock_timestamp()
            UNION ALL
            SELECT 1 FROM class_works w
            JOIN follow_along_questions q ON q.class_work_id=w.id
            JOIN follow_along_attempts a ON a.question_id=q.id
            WHERE w.student_id=$1 AND a.lease_id IS NOT NULL AND a.lease_expires_at>clock_timestamp()
        )",
    )
    .bind(auth.subject)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if occupied {
        return Err(AppError::conflict(
            ErrorCode::FollowAlongAttemptInProgress,
            None,
            "本次跟读仍在评测",
        ));
    }
    let provider = state
        .follow_along_speech
        .clone()
        .ok_or_else(service_disabled)?;
    reserve_assessment(&state, auth.subject).await?;
    let lease = Uuid::now_v7();
    // The provider's configured maximum request time is two minutes. A longer lease lets
    // a retry recover after a process crash without competing with a live evaluation.
    sqlx::query(
        "INSERT INTO follow_along_attempts(question_id,id,lease_id,lease_expires_at,audio_digest)
         VALUES ($1,$2,$3,clock_timestamp()+interval '3 minutes',$4)
         ON CONFLICT(question_id,id) DO UPDATE SET lease_id=excluded.lease_id,lease_expires_at=excluded.lease_expires_at",
    )
    .bind(path.question)
    .bind(path.attempt)
    .bind(lease)
    .bind(digest.as_slice())
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;

    // A lost HTTP response must not discard a completed assessment. This task owns the
    // recording until the provider returns, independently of the request's lifetime.
    tokio::spawn(async move {
        let result = provider
            .assess(
                wav,
                &question.snapshot.word,
                question.snapshot.locale.as_str(),
            )
            .await;
        settle_attempt(&state, &auth, path, lease, result, scope).await
    })
    .await
    .map_err(AppError::internal)?
}

async fn settle_attempt(
    state: &AppState,
    auth: &AuthUser,
    path: AttemptPath,
    lease: Uuid,
    result: Result<AssessmentOutcome, AppError>,
    scope: AssessmentScope,
) -> Result<FollowAlongAssessment, AppError> {
    if let AssessmentScope::ClassTask { v2, remedy } = scope {
        return match crate::teacher_classes::practice::speech_attempt_context(
            state,
            auth,
            path.run,
            path.question,
            v2,
            remedy,
        )
        .await
        {
            Ok((tx, _, _)) => settle_in(tx, path, lease, result).await,
            Err(error) => {
                let tx = state.pool.begin().await.map_err(AppError::internal)?;
                // The provider already accepted these bytes. Settle a live
                // v2 lease under its original identity even after early closure,
                // without releasing content or recording a first answer.
                if v2 {
                    let mut tx = tx;
                    let ended:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM class_works w JOIN class_tasks t ON t.id=w.task_id
                      JOIN follow_along_questions q ON q.class_work_id=w.id WHERE w.id=$1 AND w.student_id=$2
                      AND q.id=$3 AND t.assignment_version=2 AND t.ended_at IS NOT NULL)")
                      .bind(path.run).bind(auth.subject).bind(path.question).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
                    if ended {
                        settle_in(tx, path, lease, result).await?;
                        return Err(error);
                    }
                    return settle_in(tx, path, lease, Err(error)).await;
                }
                settle_in(tx, path, lease, Err(error)).await
            }
        };
    }
    if scope == AssessmentScope::PersonalTask {
        let (mut tx, run) = task_speech::begin_run(&state.pool, auth, path.run).await?;
        let available = task_speech::require_current(&mut tx, auth, &run, path.question).await;
        return settle_in(tx, path, lease, available.and(result)).await;
    }
    let (mut tx, run) = begin_run(state, auth, path.run).await?;
    let available = async {
        let question = require_current(&mut tx, &run, path.question).await?;
        check_source(&mut tx, auth, &run, &question)
            .await?
            .ok_or_else(unavailable)
    }
    .await;
    settle_in(tx, path, lease, available.and(result)).await
}

async fn settle_in(
    mut tx: Tx<'_>,
    path: AttemptPath,
    lease: Uuid,
    result: Result<AssessmentOutcome, AppError>,
) -> Result<FollowAlongAssessment, AppError> {
    let attempt = saved_attempt(&mut tx, path.question, path.attempt)
        .await?
        .filter(|attempt| attempt.lease_id == Some(lease))
        .ok_or_else(changed)?;
    if attempt.canceled {
        release_attempt(&mut tx, path).await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Err(changed());
    }
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            release_attempt(&mut tx, path).await?;
            tx.commit().await.map_err(AppError::internal)?;
            return Err(error);
        }
    };
    sqlx::query(
        "UPDATE follow_along_attempts SET lease_id=NULL,lease_expires_at=NULL,outcome=$3,assessment_version=$4
         WHERE question_id=$1 AND id=$2",
    )
    .bind(path.question)
    .bind(path.attempt)
    .bind(outcome.as_str())
    .bind(ASSESSMENT_VERSION)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(FollowAlongAssessment {
        attempt_id: path.attempt,
        outcome: match outcome {
            AssessmentOutcome::Confirmed => FollowAlongOutcome::Confirmed,
            AssessmentOutcome::Uncertain => FollowAlongOutcome::Uncertain,
            AssessmentOutcome::NoSpeech => FollowAlongOutcome::NoSpeech,
        },
    })
}

async fn release_attempt(tx: &mut Tx<'_>, path: AttemptPath) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE follow_along_attempts SET lease_id=NULL,lease_expires_at=NULL WHERE question_id=$1 AND id=$2",
    )
    .bind(path.question)
    .bind(path.attempt)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}
