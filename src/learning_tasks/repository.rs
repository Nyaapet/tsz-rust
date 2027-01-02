use super::{
    dto::*,
    question::{AnswerSnapshot, LearningSource},
};
use crate::{
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    lexicon::published::{self, CurrentPublication, LearningSourceUse},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::HashMap;
use uuid::Uuid;
pub type Tx<'a> = Transaction<'a, Postgres>;
pub fn conflict(message: &str) -> AppError {
    AppError::conflict(ErrorCode::LearningTaskConflict, None, message)
}
pub fn unavailable() -> AppError {
    AppError::conflict(
        ErrorCode::LearningRunUnavailable,
        None,
        "来源已失效、任务已结束或轮次不可继续，请查看进度后明确重新开始",
    )
}
pub fn invalid(message: &str) -> AppError {
    AppError::bad_request(ErrorCode::InvalidRequestBody, message)
}
pub async fn now(tx: &mut Tx<'_>) -> Result<DateTime<Utc>, AppError> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)
}
pub async fn learner(tx: &mut Tx<'_>, auth: &AuthUser) -> Result<LearningContext, AppError> {
    #[derive(sqlx::FromRow)]
    struct LearnerRow {
        status: String,
        phone_bound: bool,
        security_version: i64,
        student: bool,
        cefr_level: Option<String>,
        english_variant: Option<String>,
    }

    let row: Option<LearnerRow> = sqlx::query_as(
        "SELECT u.status,u.phone IS NOT NULL AS phone_bound,u.security_version,
                EXISTS(SELECT 1 FROM user_roles WHERE user_id=u.id AND role='student') AS student,
                p.cefr_level,p.english_variant
         FROM users u LEFT JOIN student_profiles p ON p.user_id=u.id WHERE u.id=$1",
    )
    .bind(auth.subject)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let Some(row) =
        row.filter(|r| r.status == "active" && r.security_version == auth.security_version)
    else {
        return Err(AppError::unauthorized(
            ErrorCode::InvalidToken,
            "会话已失效",
        ));
    };
    if !row.phone_bound {
        return Err(AppError::forbidden(
            ErrorCode::PhoneBindingRequired,
            "请先绑定手机号",
        ));
    }
    crate::account_deletion::ensure_not_effective_in(tx, auth.subject).await?;
    if !row.student {
        return Err(AppError::forbidden(ErrorCode::Forbidden, "需要学生资格"));
    }
    let (Some(cefr_level), Some(english_variant)) = (row.cefr_level, row.english_variant) else {
        return Err(AppError::conflict(
            ErrorCode::LearningSettingsRequired,
            None,
            "请先完成学习设置",
        ));
    };
    Ok(LearningContext {
        cefr_level,
        english_variant,
    })
}
/// Plan views and previews don't change accounts or settle rewards. Share the
/// library reader's lock while still serializing with account and learning writes.
pub(super) async fn begin_plan_read(
    pool: &PgPool,
    auth: &AuthUser,
    lists: &[Uuid],
) -> Result<Tx<'static>, AppError> {
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    let lock_start = std::time::Instant::now();
    sqlx::query(
        "SELECT id FROM users WHERE id=$1 OR id IN (
            SELECT owner_user_id FROM wordlists WHERE id=ANY($2)
         ) ORDER BY id FOR SHARE",
    )
    .bind(auth.subject)
    .bind(lists)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let lock_ms = lock_start.elapsed().as_millis() as u64;
    if lock_ms >= 100 {
        tracing::info!(event = "plan_account_lock", lock_ms);
    }
    learner(&mut tx, auth).await?;
    Ok(tx)
}

/// All account locks precede task/run/source locks. Owners are immutable on wordlists;
/// missing owners/lists are handled by source availability, never retried indefinitely.
pub async fn begin<'a>(
    pool: &'a PgPool,
    auth: &AuthUser,
    lists: &[Uuid],
) -> Result<Tx<'a>, AppError> {
    begin_on(
        pool.acquire().await.map_err(AppError::internal)?,
        auth,
        lists,
    )
    .await
}

pub(super) async fn begin_on(
    connection: sqlx::pool::PoolConnection<Postgres>,
    auth: &AuthUser,
    lists: &[Uuid],
) -> Result<Tx<'static>, AppError> {
    let mut tx = Transaction::begin(connection, None)
        .await
        .map_err(AppError::internal)?;
    // List owners and attribution are immutable. Lock all participants in ID
    // order before acquiring task, source or wallet locks.
    sqlx::query(
        "SELECT id FROM users WHERE id IN (
            SELECT $1::uuid
            UNION ALL SELECT owner_user_id FROM wordlists WHERE id=ANY($2)
            UNION ALL SELECT inviter_user_id FROM invitation_reward_candidates WHERE invitee_user_id=$1
         ) ORDER BY id FOR UPDATE",
    )
    .bind(auth.subject)
    .bind(lists)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    learner(&mut tx, auth).await?;
    Ok(tx)
}
pub async fn task(tx: &mut Tx<'_>, auth: &AuthUser, id: Uuid) -> Result<LearningTask, AppError> {
    sqlx::query_as("SELECT NULLIF(question_type,'spelling_zh_to_en') AS question_type,id,name,task_type,wordlist_ids,daily_question_count,ends_at,state,revision,created_at FROM learning_tasks WHERE id=$1 AND user_id=$2 AND private_practice.readable(user_id,wordlist_ids) FOR UPDATE").bind(id).bind(auth.subject).fetch_optional(&mut **tx).await.map_err(AppError::internal)?.ok_or_else(||AppError::not_found("任务不存在"))
}
pub async fn task_lists(pool: &PgPool, auth: &AuthUser, id: Uuid) -> Result<Vec<Uuid>, AppError> {
    sqlx::query_scalar("SELECT wordlist_ids FROM learning_tasks WHERE id=$1 AND user_id=$2")
        .bind(id)
        .bind(auth.subject)
        .fetch_optional(pool)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("任务不存在"))
}
/// Discover the immutable account lock set without examining answer keys.
/// Authorization and mutable task/run state are checked again under lock.
pub(super) async fn run_scope(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
) -> Result<Option<(Uuid, Vec<Uuid>)>, AppError> {
    sqlx::query_as(
        "SELECT r.task_id,t.wordlist_ids FROM learning_runs r
         JOIN learning_tasks t ON t.id=r.task_id AND t.user_id=r.user_id
         WHERE r.id=$1 AND r.user_id=$2",
    )
    .bind(id)
    .bind(auth.subject)
    .fetch_optional(pool)
    .await
    .map_err(AppError::internal)
}

pub async fn run_task(pool: &PgPool, auth: &AuthUser, id: Uuid) -> Result<Uuid, AppError> {
    sqlx::query_scalar("SELECT task_id FROM learning_runs WHERE id=$1 AND user_id=$2")
        .bind(id)
        .bind(auth.subject)
        .fetch_optional(pool)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("轮次不存在"))
}
#[derive(sqlx::FromRow)]
pub struct RunRow {
    pub practice_mode: Option<String>,
    pub question_type: String,
    pub cycle_id: Option<Uuid>,
    pub active_phase_index: i16,
    pub phase_state: String,
    pub id: Uuid,
    pub task_id: Uuid,
    pub task_type: LearningTaskType,
    pub task_revision: i64,
    pub business_day: Option<NaiveDate>,
    pub expires_at: Option<DateTime<Utc>>,
    pub settings_snapshot: serde_json::Value,
    pub target_count: i32,
    pub state: LearningRunState,
    pub generation_version: String,
    pub grading_version: String,
    pub started_at: DateTime<Utc>,
}
pub async fn run(tx: &mut Tx<'_>, auth: &AuthUser, id: Uuid) -> Result<RunRow, AppError> {
    sqlx::query_as("SELECT * FROM learning_runs WHERE id=$1 AND user_id=$2 FOR UPDATE")
        .bind(id)
        .bind(auth.subject)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("轮次不存在"))
}
#[derive(sqlx::FromRow)]
pub struct QuestionRow {
    #[sqlx(default)]
    pub adaptive_result: Option<String>,
    #[sqlx(default)]
    pub feedback_pending: bool,
    #[sqlx(default)]
    pub(crate) translation_progress:
        Option<sqlx::types::Json<super::translation::TranslationProgress>>,
    // Cycle-unit projections have no per-attempt hint event.
    #[sqlx(default)]
    pub spelling_hint_seen: bool,
    pub publication_id: Option<Uuid>,
    pub custom_item_id: Option<Uuid>,
    pub practice_kind: String,
    pub phase_index: Option<i16>,
    pub cycle_unit_id: Option<Uuid>,
    pub id: Uuid,
    pub position: i32,
    pub source_wordlist_id: Uuid,
    pub source_membership_id: Uuid,
    pub source_public_generation: Option<i64>,
    pub entry_id: Option<Uuid>,
    pub entry_archive_generation: Option<i64>,
    pub pos_id: Option<Uuid>,
    pub sense_id: Option<Uuid>,
    pub phase_id: Option<Uuid>,
    pub prompt_snapshot: serde_json::Value,
    pub answer_snapshot: serde_json::Value,
}
pub async fn questions(tx: &mut Tx<'_>, id: Uuid) -> Result<Vec<QuestionRow>, AppError> {
    sqlx::query_as(
        "SELECT id, position, source_wordlist_id, source_membership_id, source_public_generation,
        entry_id, entry_archive_generation, publication_id, pos_id, sense_id, prompt_snapshot, answer_snapshot,
        cycle_unit_id, practice_kind, phase_id, phase_index, custom_item_id, translation_progress,
        CASE WHEN adaptive_round IS NOT NULL THEN
         (SELECT u.adaptive->>'result' FROM learning_cycle_units u JOIN learning_answers a ON a.id=u.covered_answer_id
          WHERE u.id=q.cycle_unit_id AND a.question_id=q.id) END AS adaptive_result,
        CASE WHEN adaptive_round<=2 THEN NOT EXISTS(
           SELECT FROM learning_questions confirm JOIN learning_answers a ON a.question_id=confirm.id
           WHERE confirm.run_id=q.run_id AND confirm.cycle_unit_id=q.cycle_unit_id
           AND confirm.adaptive_round=CASE WHEN EXISTS(
             SELECT FROM learning_questions first WHERE first.run_id=q.run_id AND first.cycle_unit_id=q.cycle_unit_id
             AND first.adaptive_round=1 AND (first.answer_snapshot ? 'choice' OR first.answer_snapshot ? 'multi_select')
           ) THEN 3 ELSE 2 END)
           ELSE false END AS feedback_pending,
        EXISTS(SELECT FROM learning_question_spelling_hints h WHERE h.question_id=q.id) AS spelling_hint_seen
        FROM learning_questions q WHERE run_id=$1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}
#[derive(sqlx::FromRow)]
pub struct PhaseRow {
    pub id: Uuid,
    pub phase_index: i16,
    pub kind: String,
    pub state: String,
    pub question_count: i32,
    pub answered_count: i32,
    pub correct_count: i32,
    pub skipped_count: i32,
    pub summary: Option<serde_json::Value>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}
pub async fn phases(tx: &mut Tx<'_>, id: Uuid) -> Result<Vec<PhaseRow>, AppError> {
    sqlx::query_as(
        "SELECT id,phase_index,kind,state,question_count,answered_count,correct_count,
                skipped_count,summary,started_at,completed_at
         FROM learning_run_phases WHERE run_id=$1 ORDER BY phase_index",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}
#[derive(sqlx::FromRow)]
pub struct AnswerRow {
    pub id: Uuid,
    pub question_id: Uuid,
    pub submitted_answer: String,
    pub grading_version: String,
    pub is_correct: bool,
    pub accepted_at: DateTime<Utc>,
}
pub async fn answers(tx: &mut Tx<'_>, id: Uuid) -> Result<HashMap<Uuid, AnswerRow>, AppError> {
    let rows: Vec<AnswerRow> = sqlx::query_as("SELECT * FROM learning_answers WHERE run_id=$1")
        .bind(id)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(rows.into_iter().map(|r| (r.question_id, r)).collect())
}
#[derive(sqlx::FromRow)]
pub struct CustomSource {
    pub wordlist_id: Uuid,
    pub item_id: Uuid,
    pub learning_membership_id: Uuid,
    pub custom_word: sqlx::types::Json<crate::wordlists::dto::CustomWord>,
}
pub struct SourceAccess {
    pub practice_run: Option<String>,
    denied_multiselect: std::collections::HashSet<Uuid>,
    pub custom: Vec<CustomSource>,
    pub multi_publications: std::collections::HashSet<(Uuid, Uuid)>,
    pub choice_fingerprints: std::collections::HashSet<String>,
    pub lists: HashMap<Uuid, (i64, Option<i64>)>,
    pub(crate) entries: HashMap<Uuid, CurrentPublication>,
    // A board can check publication identity without deserializing document bodies.
    board_entries: HashMap<Uuid, (Uuid, i64, bool)>,
    pub members: HashMap<(Uuid, Uuid), Uuid>,
    pub ordered: Vec<(Uuid, Uuid)>,
    /// Per source, the public generations whose deletion grace is still open.
    /// A borrowed question only qualifies when its recorded generation matches.
    pub grace: HashMap<Uuid, HashMap<i64, DateTime<Utc>>>,
}
pub async fn sources(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    ids: &[Uuid],
) -> Result<SourceAccess, AppError> {
    source_access(tx, auth.subject, ids, SourceScope::All, None).await
}
/// Grace is scoped to a run, not a task or user: only a run that was already in
/// flight when the wordlist was deleted may finish from its frozen questions.
// A custom question has no entry_id of its own. Lock and validate any
// platform distractors through the same list-scoped access as other sources.
fn question_entries(q: &QuestionRow) -> impl Iterator<Item = Uuid> + '_ {
    q.entry_id.into_iter().chain(
        q.answer_snapshot
            .get("custom_options")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .chain(
                q.answer_snapshot
                    .get("custom_variants")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_array())
                    .flatten(),
            )
            .filter_map(|o| {
                o.get("platform")?
                    .get("entry")?
                    .as_str()?
                    .parse::<Uuid>()
                    .ok()
            }),
    )
}

pub async fn sources_for_questions(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    ids: &[Uuid],
    run: &RunRow,
    questions: &[QuestionRow],
) -> Result<SourceAccess, AppError> {
    question_sources_for_user(tx, auth.subject, ids, run, questions).await
}

pub(super) async fn question_sources_for_user(
    tx: &mut Tx<'_>,
    user: Uuid,
    ids: &[Uuid],
    run: &RunRow,
    questions: &[QuestionRow],
) -> Result<SourceAccess, AppError> {
    let refs: Vec<_> = questions.iter().collect();
    let entries: Vec<_> = questions.iter().flat_map(question_entries).collect();
    let mut access =
        source_access(tx, user, ids, SourceScope::Selected(&entries), Some(run)).await?;
    add_choice_sources(
        tx,
        &mut access,
        &refs,
        LearningSourceUse::ExistingQuestion,
        Some(run.started_at),
        None,
    )
    .await?;
    Ok(access)
}
pub async fn sources_for_units(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    ids: &[Uuid],
    questions: &[&QuestionRow],
) -> Result<SourceAccess, AppError> {
    let entries: Vec<_> = questions.iter().flat_map(|q| question_entries(q)).collect();
    let access =
        source_access(tx, auth.subject, ids, SourceScope::Selected(&entries), None).await?;
    with_unit_choices(tx, access, questions).await
}

// An entry writer must not acquire list row locks in the opposite order
// from a student opening a batch. This scope never authorizes a new run.
pub(super) async fn projection_sources(
    tx: &mut Tx<'_>,
    student: Uuid,
    ids: &[Uuid],
    questions: &[&QuestionRow],
) -> Result<SourceAccess, AppError> {
    let entries: Vec<_> = questions.iter().flat_map(|q| question_entries(q)).collect();
    let access = source_access(tx, student, ids, SourceScope::Projection(&entries), None).await?;
    with_unit_choices(tx, access, questions).await
}

async fn with_unit_choices(
    tx: &mut Tx<'_>,
    mut access: SourceAccess,
    questions: &[&QuestionRow],
) -> Result<SourceAccess, AppError> {
    access
        .entries
        .retain(|_, publication| LearningSourceUse::NewQuestion.accepts(publication));
    add_choice_sources(
        tx,
        &mut access,
        questions,
        LearningSourceUse::NewQuestion,
        None,
        None,
    )
    .await?;
    Ok(access)
}
pub async fn sources_for_entries(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    ids: &[Uuid],
    entries: &[Uuid],
) -> Result<SourceAccess, AppError> {
    source_access(tx, auth.subject, ids, SourceScope::Selected(entries), None).await
}
async fn add_choice_sources(
    tx: &mut Tx<'_>,
    access: &mut SourceAccess,
    questions: &[&QuestionRow],
    usage: LearningSourceUse,
    started_at: Option<DateTime<Utc>>,
    cache: Option<&BoardFingerprints>,
) -> Result<(), AppError> {
    let mut ids = Vec::new();
    let mut multi_ids = Vec::new();
    let mut with_context = false;
    let policy = if access.practice_run.is_some() {
        super::question::structured::curated::Policy::load(tx).await?
    } else {
        Default::default()
    };
    for q in questions {
        if let Some(value) = q
            .answer_snapshot
            .get("multi_select")
            .filter(|v| !v.is_null())
        {
            let multi: super::question::structured::MultiSelectSnapshot =
                Deserialize::deserialize(value).map_err(AppError::internal)?;
            if !started_at.map_or_else(
                || policy.allows(&multi, true),
                |started_at| policy.allows_existing(&multi, started_at),
            ) {
                access.denied_multiselect.insert(q.id);
            }
            multi_ids.extend(multi.options.iter().map(|o| o.source.entry_id));
        }
        if let Some(value) = q.answer_snapshot.get("choice").filter(|v| !v.is_null()) {
            let choice: crate::question_bank::learning::ChoiceSnapshot =
                Deserialize::deserialize(value).map_err(AppError::internal)?;
            with_context |= choice
                .usage
                .as_ref()
                .is_some_and(|u| u.is_sentence == Some(true));
            ids.push(choice.content.target.source.entry_id);
            if !choice.deferred {
                ids.extend(
                    choice
                        .content
                        .options
                        .iter()
                        .map(|o| o.candidate.source.entry_id),
                );
            }
        }
    }
    if !multi_ids.is_empty() {
        multi_ids.sort_unstable();
        multi_ids.dedup();
        published::lock_learning_entries(tx, &multi_ids).await?;
        // A large ANY list can turn the publication view into a catalogue
        // scan. Keep each option lookup correlated after locking the batch.
        let query = if access.practice_run.is_none() && !published::private_scope(tx).await? {
            "SELECT p.entry_id,p.publication_id FROM unnest($1::uuid[]) i(id)
             CROSS JOIN LATERAL (
                 SELECT entry_id,publication_id FROM learning_source.current_publications
                 WHERE entry_id=i.id AND is_next AND teaching_eligible OFFSET 0
             ) p"
        } else {
            "SELECT entry_id,publication_id FROM private_practice.current_publications
             WHERE is_next AND teaching_eligible AND entry_id=ANY($1)"
        };
        let publications: Vec<(Uuid, Uuid)> = sqlx::query_as(query)
            .bind(&multi_ids)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        access.multi_publications.extend(publications);
    }
    ids.sort();
    ids.dedup();
    if !ids.is_empty() {
        access.choice_fingerprints = if let Some(cache) = cache {
            cache.resolve(tx, &ids, usage, with_context).await?
        } else {
            crate::question_bank::learning::fingerprints(
                tx,
                &ids,
                usage,
                &access.entries,
                with_context,
            )
            .await?
        };
    }
    if matches!(usage, LearningSourceUse::ExistingQuestion) && !access.denied_multiselect.is_empty()
    {
        // Emergency withdrawal denies unanswered attempts, never historical feedback.
        let answered: Vec<Uuid> = sqlx::query_scalar(
            "SELECT question_id FROM learning_answers WHERE question_id=ANY($1)",
        )
        .bind(
            access
                .denied_multiselect
                .iter()
                .copied()
                .collect::<Vec<_>>(),
        )
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        for id in answered {
            access.denied_multiselect.remove(&id);
        }
    }
    Ok(())
}
async fn deletion_grace(
    tx: &mut Tx<'_>,
    run: &RunRow,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, HashMap<i64, DateTime<Utc>>>, AppError> {
    let completed_at: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT completed_at FROM learning_completions WHERE run_id=$1")
            .bind(run.id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    let rows: Vec<(Uuid, i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT wordlist_id,public_generation,max(grace_until) FROM wordlist_deletion_events WHERE wordlist_id=ANY($1) AND prior_state='published' AND deleted_at>$2 AND grace_until>clock_timestamp() AND ($3::timestamptz IS NULL OR deleted_at<=$3) GROUP BY wordlist_id,public_generation",
    )
    .bind(ids)
    .bind(run.started_at)
    .bind(completed_at)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut grace: HashMap<Uuid, HashMap<i64, DateTime<Utc>>> = HashMap::new();
    for (id, generation, until) in rows {
        grace.entry(id).or_default().insert(generation, until);
    }
    Ok(grace)
}
enum SourceScope<'a> {
    All,
    Selected(&'a [Uuid]),
    Projection(&'a [Uuid]),
    Memberships(Option<&'a [Uuid]>),
}

mod fingerprints;
pub(crate) use fingerprints::BoardFingerprints;

/// Shared membership and publication identities for a locked batch. Question
/// options are checked per cycle. Run-specific deletion grace uses separate access.
pub(super) struct BoardSources {
    access: SourceAccess,
    pub(super) fingerprints: std::sync::Arc<BoardFingerprints>,
}

impl BoardSources {
    pub(super) async fn load(
        tx: &mut Tx<'_>,
        auth: &AuthUser,
        lists: &[Uuid],
        cycles: &[Uuid],
        fingerprints: std::sync::Arc<BoardFingerprints>,
    ) -> Result<Option<Self>, AppError> {
        let entries: Vec<Uuid> = sqlx::query_scalar(
            "SELECT entry_id FROM learning_cycle_units
             WHERE cycle_id=ANY($1) AND entry_id IS NOT NULL
             UNION
             SELECT (opt#>>'{platform,entry}')::uuid FROM learning_cycle_units u
             CROSS JOIN LATERAL jsonb_path_query(
                 jsonb_build_array(u.answer_snapshot->'custom_options') ||
                 COALESCE(u.answer_snapshot->'custom_variants','[]'::jsonb), '$[*][*]'
             ) opt
             WHERE u.cycle_id=ANY($1) AND u.custom_item_id IS NOT NULL AND opt ? 'platform'
             ORDER BY entry_id LIMIT 1001",
        )
        .bind(cycles)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if entries.len() > 1000 || (entries.is_empty() && cycles.len() == 1) {
            return Ok(None);
        }
        Self::load_entries(tx, auth, lists, &entries, fingerprints).await
    }

    // Callers supply the sorted, distinct IDs of the locked cycle or batch.
    pub(super) async fn load_entries(
        tx: &mut Tx<'_>,
        auth: &AuthUser,
        lists: &[Uuid],
        entries: &[Uuid],
        fingerprints: std::sync::Arc<BoardFingerprints>,
    ) -> Result<Option<Self>, AppError> {
        // Custom-only cycles share list membership and current word content too.
        // A single such cycle (including direct practice) has nothing to share.
        let scope = if entries.is_empty() {
            SourceScope::Selected(entries)
        } else {
            SourceScope::Memberships(Some(entries))
        };
        let mut access = source_access(tx, auth.subject, lists, scope, None).await?;
        if access.practice_run.is_some() {
            return Ok(None);
        }
        if !entries.is_empty() {
            access.load_board_entries(tx, entries, true).await?;
        }
        Ok(Some(Self {
            access,
            fingerprints,
        }))
    }

    pub(super) async fn for_start(
        mut self,
        tx: &mut Tx<'_>,
        questions: &[&QuestionRow],
    ) -> Result<SourceAccess, AppError> {
        self.cycle(tx, questions).await?;
        Ok(self.access)
    }

    pub(super) async fn cycle(
        &mut self,
        tx: &mut Tx<'_>,
        questions: &[&QuestionRow],
    ) -> Result<&SourceAccess, AppError> {
        let access = &mut self.access;
        access.multi_publications.clear();
        access.denied_multiselect.clear();
        access.choice_fingerprints.clear();
        add_choice_sources(
            tx,
            access,
            questions,
            LearningSourceUse::NewQuestion,
            None,
            Some(&self.fingerprints),
        )
        .await?;
        Ok(access)
    }
}

// Reuse only public choice projections. Each call still reads memberships,
// locks publications and verifies the live catalogue. Runs with spelling
// fallbacks need full documents for learning memory at settlement.
pub(super) fn progress_cache<'a>(
    cache: Option<&'a BoardFingerprints>,
    run: &RunRow,
    questions: &[QuestionRow],
) -> Option<&'a BoardFingerprints> {
    use crate::question_bank::learning::{CHOICE, CHOICE_EN_TO_ZH};
    cache.filter(|_| {
        run.practice_mode.as_deref() == Some(super::mastery::MODE)
            && matches!(run.question_type.as_str(), CHOICE | CHOICE_EN_TO_ZH)
            && questions.iter().all(|q| {
                q.entry_id.is_some()
                    && q.custom_item_id.is_none()
                    && q.answer_snapshot
                        .get("choice")
                        .is_some_and(serde_json::Value::is_object)
            })
    })
}

pub(super) async fn progress_sources(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
    run: &RunRow,
    questions: &[QuestionRow],
    cache: Option<&BoardFingerprints>,
) -> Result<SourceAccess, AppError> {
    if let Some(cache) = progress_cache(cache, run, questions) {
        return board_run_sources(tx, auth, lists, run, questions, Some(cache)).await;
    }
    view_sources(tx, auth, lists, run, questions).await
}

// Existing prompts and feedback come from frozen questions. Read only current
// publication identities, with the same locks, grace and private-grant fallback
// as board reads. Audio and memory writes still require the full publication.
pub(super) async fn view_sources(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
    run: &RunRow,
    questions: &[QuestionRow],
) -> Result<SourceAccess, AppError> {
    // Without a shared fingerprint cache, choice projection needs the target
    // documents anyway. Load them in the original batch with the other options.
    if questions.iter().any(|q| {
        q.answer_snapshot
            .get("choice")
            .is_some_and(serde_json::Value::is_object)
    }) {
        return sources_for_questions(tx, auth, lists, run, questions).await;
    }
    board_run_sources(tx, auth, lists, run, questions, None).await
}

pub(super) async fn board_run_sources(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
    run: &RunRow,
    questions: &[QuestionRow],
    cache: Option<&BoardFingerprints>,
) -> Result<SourceAccess, AppError> {
    let mut entries: Vec<_> = questions.iter().flat_map(question_entries).collect();
    if entries.is_empty() {
        // No publication locks or fingerprints are needed for a custom-only run.
        return sources_for_questions(tx, auth, lists, run, questions).await;
    }
    entries.sort_unstable();
    entries.dedup();
    if entries.len() > 1000 {
        return Err(invalid("来源超过 1000 个词条，请拆分任务"));
    }
    let mut access = source_access(
        tx,
        auth.subject,
        lists,
        SourceScope::Memberships(Some(&entries)),
        Some(run),
    )
    .await?;
    if access.practice_run.is_some() {
        return sources_for_questions(tx, auth, lists, run, questions).await;
    }
    access.load_board_entries(tx, &entries, false).await?;
    let refs: Vec<_> = questions.iter().collect();
    add_choice_sources(
        tx,
        &mut access,
        &refs,
        LearningSourceUse::ExistingQuestion,
        Some(run.started_at),
        cache,
    )
    .await?;
    Ok(access)
}

/// Progress reads the whole list, loading publication snapshots in bounded batches.
pub(super) async fn progress_memberships(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    id: Uuid,
) -> Result<SourceAccess, AppError> {
    source_access(
        tx,
        auth.subject,
        &[id],
        SourceScope::Memberships(None),
        None,
    )
    .await
}

/// The caller must check teacher ownership and the class sharing policy before projection.
pub(crate) async fn sources_for_owner(
    tx: &mut Tx<'_>,
    owner: Uuid,
    ids: &[Uuid],
) -> Result<SourceAccess, AppError> {
    source_access(tx, owner, ids, SourceScope::All, None).await
}
async fn source_access(
    tx: &mut Tx<'_>,
    subject: Uuid,
    ids: &[Uuid],
    scope: SourceScope<'_>,
    run: Option<&RunRow>,
) -> Result<SourceAccess, AppError> {
    let practice_run = crate::private_practice::authorize(tx, subject, ids).await?;
    // Lock the wordlist rows before reading deletion events. A concurrent delete
    // holds the same row lock and inserts its event in the same transaction, so
    // this order cannot observe a deleted row without its grace event.
    // Projection stores only replacement grouping IDs. An account suspension
    // is reversible and must not erase those IDs. check_in_owner_enabled
    // independently gates every obligation. No exercise read uses this scope.
    let projection = matches!(scope, SourceScope::Projection(_));
    let list_query = if projection {
        "SELECT id,owner_user_id,state,revision,learning_public_generation FROM wordlists WHERE id=ANY($1) ORDER BY id"
    } else {
        "SELECT id,owner_user_id,state,revision,learning_public_generation FROM wordlists WHERE id=ANY($1) ORDER BY id FOR SHARE"
    };
    let rows: Vec<(Uuid, Option<Uuid>, String, i64, i64)> = sqlx::query_as(list_query)
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let mut grace = match run {
        Some(run) => deletion_grace(tx, run, ids).await?,
        None => HashMap::new(),
    };
    // Check all owners after acquiring the list locks. The deadline check
    // below still runs again after publication locks have been acquired.
    let owners: Vec<_> = rows.iter().filter_map(|row| row.1).collect();
    let active_owners: std::collections::HashSet<Uuid> = if projection || owners.is_empty() {
        Default::default()
    } else {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT u.id FROM users u WHERE u.id=ANY($1) AND u.status='active'
             AND NOT EXISTS (SELECT FROM account_deletion_requests d WHERE d.user_id=u.id
                 AND d.status='pending' AND d.effective_at<=clock_timestamp())",
        )
        .bind(&owners)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .collect()
    };
    let mut lists = HashMap::new();
    for (id, owner, state, revision, generation) in rows {
        let active = owner.is_none_or(|id| active_owners.contains(&id));
        let in_grace = grace.contains_key(&id);
        if in_grace || ((projection || active) && (owner == Some(subject) || state == "published"))
        {
            lists.insert(
                id,
                (
                    revision,
                    if in_grace {
                        None
                    } else {
                        (owner != Some(subject)).then_some(generation)
                    },
                ),
            );
        }
    }
    for id in grace.keys() {
        lists.entry(*id).or_insert((0, None));
    }
    let visible_ids: Vec<_> = ids
        .iter()
        .copied()
        .filter(|id| lists.contains_key(id))
        .collect();
    let fixed_entries = match scope {
        SourceScope::Selected(entries) | SourceScope::Projection(entries) => Some(entries),
        SourceScope::Memberships(entries) => entries,
        SourceScope::All => None,
    };
    let members:Vec<(Uuid,Uuid,Uuid)>=sqlx::query_as("SELECT wordlist_id,entry_id,learning_membership_id FROM wordlist_items WHERE wordlist_id=ANY($1) AND entry_id IS NOT NULL AND ($2::uuid[] IS NULL OR entry_id=ANY($2)) ORDER BY array_position($1,wordlist_id),position").bind(&visible_ids).bind(fixed_entries).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let mut entry_ids: Vec<_> = match scope {
        SourceScope::Memberships(_) => vec![],
        SourceScope::Selected(entries) | SourceScope::Projection(entries) => entries.to_vec(),
        SourceScope::All => members.iter().map(|(_, e, _)| *e).collect(),
    };
    entry_ids.sort();
    entry_ids.dedup();
    if entry_ids.len() > 1000 {
        return Err(invalid("来源超过 1000 个词条，请拆分任务"));
    }
    let entries = if entry_ids.is_empty() {
        HashMap::new()
    } else {
        published::read_learning_in(tx, &entry_ids).await?
    };
    if let SourceScope::Memberships(Some(ids)) = scope {
        published::lock_learning_entries(tx, ids).await?;
    }
    // Entry locks may have waited across an owner's deletion deadline or the grace
    // deadline. Project only after rechecking both with the database clock.
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    for generations in grace.values_mut() {
        generations.retain(|_, until| *until > now);
    }
    grace.retain(|_, generations| !generations.is_empty());
    let visible: Vec<Uuid> = sqlx::query_scalar("SELECT w.id FROM wordlists w LEFT JOIN users u ON u.id=w.owner_user_id WHERE w.id=ANY($1) AND w.deleted_at IS NULL AND ($2 OR w.owner_admin_id IS NOT NULL OR (u.status='active' AND NOT EXISTS(SELECT 1 FROM account_deletion_requests d WHERE d.user_id=u.id AND d.status='pending' AND d.effective_at<=clock_timestamp())))").bind(&visible_ids).bind(projection).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    lists.retain(|id, _| grace.contains_key(id) || visible.contains(id));
    let custom = sqlx::query_as("SELECT wordlist_id,item_id,learning_membership_id,custom_word FROM wordlist_items WHERE wordlist_id=ANY($1) AND custom_word IS NOT NULL ORDER BY array_position($1,wordlist_id),position")
        .bind(&visible_ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    Ok(SourceAccess {
        practice_run,
        custom,
        multi_publications: Default::default(),
        denied_multiselect: Default::default(),
        choice_fingerprints: Default::default(),
        lists,
        entries,
        board_entries: Default::default(),
        members: members.iter().map(|(l, e, m)| ((*l, *e), *m)).collect(),
        ordered: members.into_iter().map(|(l, e, _)| (l, e)).collect(),
        grace,
    })
}
impl SourceAccess {
    async fn load_board_entries(
        &mut self,
        tx: &mut Tx<'_>,
        ids: &[Uuid],
        new_only: bool,
    ) -> Result<(), AppError> {
        let rows: Vec<(Uuid, Uuid, i64, bool)> = sqlx::query_as(
            "SELECT p.entry_id,p.publication_id,p.wordlist_archive_generation,p.is_next AND p.teaching_eligible
             FROM unnest($1::uuid[]) i(id)
             CROSS JOIN LATERAL (
                 SELECT entry_id,publication_id,wordlist_archive_generation,is_next,teaching_eligible
                 FROM learning_source.current_publications
                 WHERE entry_id=i.id AND (NOT $2 OR (is_next AND teaching_eligible)) OFFSET 0
             ) p",
        ).bind(ids).bind(new_only).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        self.board_entries = rows
            .into_iter()
            .map(|(id, publication, generation, eligible)| {
                (id, (publication, generation, eligible))
            })
            .collect();
        Ok(())
    }

    pub(super) fn publication_identity(&self, entry: &Uuid) -> Option<(Uuid, i64, bool)> {
        self.board_entries.get(entry).copied().or_else(|| {
            self.entries.get(entry).map(|p| {
                (
                    p.publication_id,
                    p.archive_generation,
                    p.is_next && p.teaching_eligible,
                )
            })
        })
    }

    pub(crate) fn new_learning_publication(&self, entry: &Uuid) -> Option<&CurrentPublication> {
        self.entries
            .get(entry)
            .filter(|p| LearningSourceUse::NewQuestion.accepts(p))
    }

    pub fn can_practice(&self, q: &QuestionRow) -> bool {
        self.check_availability(q, true)
    }
    pub fn available(&self, q: &QuestionRow) -> bool {
        self.check_availability(q, false)
    }
    fn check_availability(&self, q: &QuestionRow, validate: bool) -> bool {
        if self.denied_multiselect.contains(&q.id) {
            return false;
        }
        if let Some(item) = q.custom_item_id {
            let Ok(snapshot) = AnswerSnapshot::deserialize(&q.answer_snapshot) else {
                return false;
            };
            if !snapshot.custom_options.is_empty()
                && !super::skills::custom::available(&snapshot, self, q)
            {
                return false;
            }
            if validate && !super::question::valid_snapshot(q, &snapshot) {
                return false;
            }
            let Some(word) = snapshot.custom_word else {
                return false;
            };
            if let Some(generations) = self.grace.get(&q.source_wordlist_id) {
                return q
                    .source_public_generation
                    .is_none_or(|g| generations.contains_key(&g));
            }
            return self
                .lists
                .get(&q.source_wordlist_id)
                .is_some_and(|(_, g)| *g == q.source_public_generation)
                && self.custom.iter().any(|s| {
                    s.wordlist_id == q.source_wordlist_id
                        && s.item_id == item
                        && s.learning_membership_id == q.source_membership_id
                        && s.custom_word.word == word.word
                        && s.custom_word.definition == word.definition
                });
        }

        self.platform_available(q) && (!validate || super::question::valid_question(q))
    }
    fn platform_available(&self, q: &QuestionRow) -> bool {
        if let Some(value) = q
            .answer_snapshot
            .get("multi_select")
            .filter(|v| !v.is_null())
        {
            let Ok(multi) = serde_json::from_value::<
                super::question::structured::MultiSelectSnapshot,
            >(value.clone()) else {
                return false;
            };
            if multi.options.iter().any(|o| {
                !self
                    .multi_publications
                    .contains(&(o.source.entry_id, o.source.publication_id))
            }) {
                return false;
            }
        }
        if let Some(choice) = q.answer_snapshot.get("choice").filter(|c| !c.is_null()) {
            let Ok(choice) = crate::question_bank::learning::ChoiceSnapshot::deserialize(choice)
            else {
                return false;
            };
            if !self
                .choice_fingerprints
                .contains(&choice.content.target.content_fingerprint)
                || (!choice.deferred
                    && (choice.content.options.len() != 4
                        || choice.content.options.iter().any(|o| {
                            !self
                                .choice_fingerprints
                                .contains(&o.candidate.content_fingerprint)
                        })))
            {
                return false;
            }
        }
        let entry_available = q
            .entry_id
            .and_then(|id| self.publication_identity(&id))
            .is_some_and(|(_, generation, eligible)| {
                Some(generation) == q.entry_archive_generation
                    && (q.answer_snapshot.get("translation").is_none() || eligible)
            });
        if let Some(generations) = self.grace.get(&q.source_wordlist_id) {
            // The wordlist and its membership may already be gone. Frozen question
            // snapshots remain sufficient for the in-flight run, but a borrowed
            // question must belong to the generation that was live at deletion.
            let generation_matches = q
                .source_public_generation
                .is_none_or(|generation| generations.contains_key(&generation));
            return generation_matches && entry_available;
        }
        entry_available && self.has_membership(q)
    }
    fn has_membership(&self, q: &QuestionRow) -> bool {
        self.lists
            .get(&q.source_wordlist_id)
            .is_some_and(|(_, generation)| *generation == q.source_public_generation)
            && q.entry_id
                .and_then(|e| self.members.get(&(q.source_wordlist_id, e)))
                == Some(&q.source_membership_id)
    }
    pub fn learning_sources(&self, profile: &str) -> Result<Vec<LearningSource>, AppError> {
        self.ordered
            .iter()
            .filter(|(list, _)| !self.grace.contains_key(list))
            .filter_map(|(list, entry)| {
                self.lists
                    .get(list)
                    .zip(self.new_learning_publication(entry))
                    .map(|((revision, generation), publication)| {
                        (list, entry, revision, generation, publication)
                    })
            })
            .map(|(l, e, r, generation, publication)| {
                Ok(LearningSource {
                    wordlist_id: *l,
                    revision: *r,
                    membership_id: self.members[&(*l, *e)],
                    public_generation: *generation,
                    entry_id: *e,
                    publication_id: publication.publication_id,
                    archive_generation: publication.archive_generation,
                    content: publication.question_content(Some(profile))?,
                })
            })
            .collect()
    }
}
pub fn question_view(
    q: &QuestionRow,
    a: Option<&AnswerRow>,
    access: &SourceAccess,
    question_type: &str,
) -> Result<LearningQuestion, AppError> {
    let visible = access.available(q) && (a.is_some() || super::question::valid_question(q));
    let snapshot: AnswerSnapshot =
        serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
    let meaning_choice = if visible && !snapshot.custom_options.is_empty() {
        Some(LearningMeaningChoice {
            custom: Some(true),
            usage: None,
            spelling: snapshot.answers[0].clone(),
            options: snapshot
                .custom_options
                .iter()
                .map(|o| LearningMeaningOption {
                    pos_label: None,
                    option_id: o.option_id.clone(),
                    definition: o.word.definition.clone(),
                })
                .collect(),
        })
    } else if visible
        && matches!(
            question_type,
            crate::question_bank::learning::CHOICE_EN_TO_ZH
                | crate::question_bank::learning::MULTI_SELECT
        )
    {
        snapshot
            .choice
            .as_ref()
            .map(|choice| {
                let options = choice
                    .options
                    .iter()
                    .map(|option| {
                        Ok(LearningMeaningOption {
                            pos_label: None,
                            option_id: option.option_id.clone(),
                            definition: choice.definition_for(option)?.to_owned(),
                        })
                    })
                    .collect::<Result<_, AppError>>()?;
                Ok::<_, AppError>(LearningMeaningChoice {
                    custom: None,
                    usage: choice.usage.clone(),
                    spelling: choice.content.target.spelling.clone(),
                    options,
                })
            })
            .transpose()?
    } else {
        None
    };
    let multi_select = snapshot
        .multi_select
        .as_ref()
        .filter(|_| visible)
        .map(|multi| LearningMultiSelect {
            list_scoped: multi.list_scoped.then_some(true),
            text: multi.prompt.clone(),
            highlight_start: multi.highlight_start,
            highlight_end: multi.highlight_end,
            options: multi
                .options
                .iter()
                .map(|o| LearningMeaningOption {
                    pos_label: None,
                    option_id: o.option_id.clone(),
                    definition: o.definition.clone(),
                })
                .collect(),
        });
    let selected_option_ids = match (a, &multi_select) {
        (Some(answer), Some(_)) if answer.submitted_answer != super::mastery::UNKNOWN => {
            Some(serde_json::from_str(&answer.submitted_answer).map_err(AppError::internal)?)
        }
        (Some(_), Some(_)) => Some(Vec::new()),
        _ => None,
    };
    let follow_along = snapshot
        .follow_along
        .as_ref()
        .and_then(|prompt| super::follow_along::question_view(q, prompt, visible));
    let translation = snapshot
        .translation
        .as_ref()
        .filter(|_| visible)
        .map(|example| match &q.translation_progress {
            Some(progress) => progress.view(example, Utc::now()),
            None => super::translation::TranslationProgress::default().view(example, Utc::now()),
        });
    let pending = q.feedback_pending && a.is_some() && follow_along.is_none();
    let mut translation = translation;
    if pending && let Some(view) = &mut translation {
        view.reference = None;
        view.first_assessment = None;
        view.rewrite_assessment = None;
        view.target_word = None;
        view.part_of_speech = None;
    }
    let feedback = a
        .filter(|_| visible && !pending)
        .map(|a| LearningAnswerFeedback {
            full_structure: snapshot.full_structure.clone(),
            follow_along_outcome: (a.grading_version == super::follow_along::GRADING_VERSION)
                .then_some(match a.submitted_answer.as_str() {
                    "confirmed" => LearningFollowAlongOutcome::Confirmed,
                    "uncertain" => LearningFollowAlongOutcome::Uncertain,
                    _ => LearningFollowAlongOutcome::Skipped,
                }),
            correct_option_ids: snapshot
                .multi_select
                .as_ref()
                .map(|multi| multi.correct_option_ids()),
            selected_option_ids,
            answer_id: a.id,
            submitted_answer: a.submitted_answer.clone(),
            is_correct: a.is_correct,
            accepted_at: a.accepted_at,
            accepted_answers: if let Some(example) = &snapshot.translation {
                vec![example.reference.clone()]
            } else if let Some(multi) = &snapshot.multi_select {
                multi
                    .options
                    .iter()
                    .filter(|o| o.correct)
                    .map(|o| o.definition.clone())
                    .collect()
            } else if !snapshot.custom_options.is_empty() {
                vec![snapshot.custom_word.as_ref().unwrap().definition.clone()]
            } else if meaning_choice.is_some() {
                snapshot
                    .choice
                    .as_ref()
                    .map(|choice| vec![choice.content.target.definition.clone()])
                    .unwrap_or_default()
            } else {
                snapshot.answers
            },
            correct_option_id: snapshot
                .choice
                .as_ref()
                .map(|choice| choice.correct_option_id.clone())
                .or_else(|| {
                    snapshot
                        .custom_options
                        .iter()
                        .find(|o| o.item_id.is_some() && o.item_id == q.custom_item_id)
                        .map(|o| o.option_id.clone())
                }),
            explanation: snapshot
                .choice
                .as_ref()
                .map(|choice| choice.content.explanation.clone()),
        });
    let spoken = snapshot.follow_along.is_some();
    let form_spelling = (visible
        && (snapshot.form_spelling || (a.is_some() && snapshot.post_answer_form))
        && !spoken
        && snapshot.choice.is_none()
        && multi_select.is_none())
    .then_some(true);
    Ok(LearningQuestion {
        group_index: None,
        group_size: None,
        skill_kind: None,
        feedback_pending: pending.then_some(true),
        adaptive_result: q.adaptive_result.clone(),
        follow_along,
        form_spelling,
        practice_kind: (q.practice_kind != "new").then(|| q.practice_kind.clone()),
        options: if visible && meaning_choice.is_none() {
            snapshot.choice.map(|choice| choice.options)
        } else {
            None
        },
        id: q.id,
        position: q.position,
        answered: a.is_some(),
        content_available: visible,
        prompt: if visible
            && translation.is_none()
            && !spoken
            && meaning_choice.is_none()
            && multi_select.is_none()
        {
            Some(serde_json::from_value(q.prompt_snapshot.clone()).map_err(AppError::internal)?)
        } else {
            None
        },
        meaning_choice,
        multi_select,
        translation,
        feedback,
    })
}
pub(crate) fn has_answerable_question(
    questions: &[QuestionRow],
    answers: &HashMap<Uuid, AnswerRow>,
    access: &SourceAccess,
) -> bool {
    questions
        .iter()
        .any(|q| !answers.contains_key(&q.id) && access.can_practice(q))
}

pub(crate) fn effective_run_state(
    row: &RunRow,
    qs: &[QuestionRow],
    access: &SourceAccess,
    time: DateTime<Utc>,
) -> LearningRunState {
    if row.state == LearningRunState::Active {
        if qs.iter().any(|q| !super::question::valid_question(q))
            || ((row.cycle_id.is_none()
                || row.practice_mode.is_some()
                || row.question_type == crate::question_bank::learning::MULTI_SELECT)
                && qs.iter().any(|q| !access.available(q)))
        {
            LearningRunState::Invalidated
        } else if row.expires_at.is_some_and(|e| e <= time) {
            LearningRunState::Expired
        } else {
            row.state
        }
    } else {
        row.state
    }
}

pub async fn run_view(
    tx: &mut Tx<'_>,
    row: &RunRow,
    qs: &[QuestionRow],
    access: &SourceAccess,
) -> Result<LearningRun, AppError> {
    let time = now(tx).await?;
    let state = effective_run_state(row, qs, access, time);
    summarize_run(tx, row, qs, state, time).await
}

pub(super) async fn summarize_run(
    tx: &mut Tx<'_>,
    row: &RunRow,
    qs: &[QuestionRow],
    state: LearningRunState,
    time: DateTime<Utc>,
) -> Result<LearningRun, AppError> {
    summarize_with_history(tx, row, qs, state, time, true).await
}

pub(super) async fn summarize_new_run(
    tx: &mut Tx<'_>,
    row: &RunRow,
    qs: &[QuestionRow],
    access: &SourceAccess,
) -> Result<LearningRun, AppError> {
    let time = now(tx).await?;
    summarize_with_history(
        tx,
        row,
        qs,
        effective_run_state(row, qs, access, time),
        time,
        false,
    )
    .await
}

async fn summarize_with_history(
    tx: &mut Tx<'_>,
    row: &RunRow,
    qs: &[QuestionRow],
    state: LearningRunState,
    time: DateTime<Utc>,
    history: bool,
) -> Result<LearningRun, AppError> {
    let (answered_count, correct_count, completion_id): (i64, i64, Option<Uuid>) = if history {
        sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE is_correct),(SELECT id FROM learning_completions WHERE run_id=$1) FROM learning_answers WHERE run_id=$1")
        .bind(row.id).fetch_one(&mut **tx).await.map_err(AppError::internal)?
    } else {
        (0, 0, None)
    };
    let mut translations = super::translation::LearningTranslationSummary::default();
    for q in qs
        .iter()
        .filter(|q| q.answer_snapshot.get("translation").is_some())
    {
        translations.question_count += 1;
        if let Some(progress) = &q.translation_progress {
            progress.count(&mut translations);
        }
    }
    let skill_progress = super::skills::progress(tx, row).await?;
    if let Some(independent) = skill_progress.as_ref().and_then(|s| s.independent_use) {
        translations.independent_count = independent;
    }
    let translation_summary = (translations.question_count > 0).then_some(translations);
    let phase_rows = phases(tx, row.id).await?;
    let phases = phase_rows
        .into_iter()
        .filter(|phase| phase.state != "skipped")
        .map(|phase| LearningPhase {
            id: phase.id,
            phase_index: phase.phase_index,
            kind: LearningPhaseKind::parse(&phase.kind).unwrap_or(LearningPhaseKind::SingleChoice),
            state: LearningPhaseState::parse(&phase.state).unwrap_or(LearningPhaseState::Pending),
            question_count: phase.question_count,
            answered_count: phase.answered_count,
            correct_count: phase.correct_count,
            skipped_count: phase.skipped_count,
            summary: phase
                .summary
                .and_then(|value| serde_json::from_value(value).ok()),
            started_at: phase.started_at,
            completed_at: phase.completed_at,
        })
        .collect();
    Ok(LearningRun {
        skill_progress,
        adaptive: super::adaptive::progress(tx, row).await?,
        translation_summary,
        practice_mode: row.practice_mode.clone(),
        phase_state: (row.practice_mode.as_deref() == Some("skill_v1"))
            .then(|| LearningRunPhaseState::parse(&row.phase_state))
            .flatten(),
        active_phase_index: (row.practice_mode.as_deref() == Some("skill_v1"))
            .then_some(row.active_phase_index),
        phases,
        id: row.id,
        task_id: row.task_id,
        task_type: row.task_type,
        state,
        question_type: row.question_type.clone(),
        task_revision: row.task_revision,
        business_day: row.business_day,
        expires_at: row.expires_at,
        started_at: row.started_at,
        server_time: time,
        settings: serde_json::from_value(row.settings_snapshot.clone())
            .map_err(AppError::internal)?,
        target_count: row.target_count,
        answered_count,
        correct_count,
        generation_version: row.generation_version.clone(),
        grading_version: row.grading_version.clone(),
        completion_id,
    })
}
pub fn page(query: &LearningPageQuery) -> Result<(u32, u32), AppError> {
    let p = query.page.unwrap_or(1);
    let s = query.page_size.unwrap_or(20);
    if p == 0 || !(1..=50).contains(&s) {
        return Err(AppError::bad_request(
            ErrorCode::InvalidQuery,
            "分页范围无效",
        ));
    }
    Ok((p, s))
}
