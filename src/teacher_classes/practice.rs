//! A learner gets a single execution per assignment. Access is the union of the
//! original, still-active recipient episodes. The browser never submits a score.
use super::model::ClassQuestionType as Kind;
use super::{
    common::*,
    model::*,
    reports::{self, Task},
    sources::Goal,
};
use crate::lexicon::published::{CurrentPublication, read_learning_in};
use crate::{
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{
        dto::{LearningMeaningChoice, LearningMeaningOption, LearningMultiSelect},
        question, repository,
        skills::{custom, dictation},
    },
    platform::hash_json,
    state::AppState,
};
use chrono::Utc;
use std::collections::HashMap;
use uuid::Uuid;

async fn lock(tx: &mut Tx<'_>, user: Uuid, id: Uuid, write: bool) -> Result<Task> {
    let select = if write {
        "SELECT t.* FROM class_tasks t JOIN class_works w ON w.task_id=t.id WHERE w.id=$1 AND w.student_id=$2 FOR UPDATE OF t"
    } else {
        "SELECT t.* FROM class_tasks t JOIN class_works w ON w.task_id=t.id WHERE w.id=$1 AND w.student_id=$2 FOR SHARE OF t"
    };
    let task: Task = sqlx::query_as(select)
        .bind(id)
        .bind(user)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(missing)?;
    sqlx::query("SELECT p.user_id FROM teacher_profiles p JOIN class_tasks t ON t.teacher_id=p.user_id WHERE t.id=$1 FOR SHARE OF p")
        .bind(task.id).execute(&mut **tx).await.map_err(AppError::internal)?;
    sqlx::query("SELECT w.id FROM wordlists w JOIN class_sources s ON s.wordlist_id=w.id WHERE s.task_id=$1 ORDER BY w.id FOR SHARE OF w")
        .bind(task.id).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(task)
}

#[derive(sqlx::FromRow)]
struct WorkView {
    #[sqlx(flatten)]
    task: Task,
    work_id: Uuid,
    active: bool,
    class_names: Vec<String>,
    wordlists: Vec<String>,
    source_count: i64,
    blocked: bool,
    can_continue: bool,
    total: i64,
    answered: i64,
    correct: i64,
    graded: i64,
    today_answered: i64,
    added: i32,
    removed: i32,
    closed_progress: Option<sqlx::types::Json<ClassProgress>>,
    closed_revision: Option<i64>,
    completed_day: Option<chrono::NaiveDate>,
    invalid_count: i64,
    has_remedy: bool,
}

impl WorkView {
    fn project(self, day: chrono::NaiveDate) -> ClassWork {
        let task = self.task;
        let closed = self.closed_progress.is_some() || self.class_names.is_empty();
        let quota = task.quota(self.total, self.answered, self.today_answered);
        let v2 = task.assignment_version == 2;
        let complete = self.total > 0 && self.total == self.answered;
        let partial =
            v2 && self.invalid_count > 0 && self.answered + self.invalid_count == self.total;
        let status = if closed {
            "expired"
        } else if v2 && complete {
            "completed"
        } else if partial {
            "partial"
        } else if task.ended_at.is_some() {
            "ended"
        } else if v2 && task.expired(day) {
            "expired"
        } else if !self.active || self.source_count == 0 {
            "paused"
        } else if self.total > 0 && self.answered == self.total {
            "completed"
        } else if task.expired(day) {
            "expired"
        } else if task.scheduled(day) {
            "scheduled"
        } else if self.total == 0 {
            "empty"
        } else if quota > 0 && self.today_answered >= quota {
            "today_completed"
        } else if !self.can_continue {
            "paused"
        } else {
            "ready"
        };
        let (done, limit) = if task.kind == "daily" {
            (self.today_answered, quota)
        } else {
            (self.answered, self.total)
        };
        let batch_start = (done.min((limit - 1).max(0)) / 20) * 20;
        let days = task
            .end_date
            .or_else(|| self.completed_day.map(|d| d + chrono::Days::new(7)))
            .map(|end| (end - day).num_days());
        let active = !closed
            && self.active
            && !self.wordlists.is_empty()
            && task.ended_at.is_none()
            && !partial
            && !task.scheduled(day)
            && days.is_none_or(|n| n >= 0);
        ClassWork {
            assignment_version: v2.then_some(task.assignment_version),
            batch_answered: v2.then_some(done - batch_start),
            batch_total: v2.then_some((limit - batch_start).min(20)),
            can_remedy: v2.then_some(active && self.has_remedy),
            remedy_days_left: days.filter(|_| v2 && active),
            invalid_count: v2.then_some(self.invalid_count),
            shortfall: v2
                .then(|| task.shortfall(day, self.total, self.answered, self.today_answered)),
            id: self.work_id,
            name: task.name,
            kind: task.kind,
            class_names: self.class_names,
            status: status.into(),
            blocked: !closed
                && task.ended_at.is_none()
                && (self.blocked || (self.answered < self.total && !self.can_continue)),
            wordlists: if self.active && !closed && task.ended_at.is_none() {
                self.wordlists
            } else {
                vec![]
            },
            progress: self.closed_progress.map(|p| p.0).unwrap_or(ClassProgress {
                total: self.total,
                answered: self.answered,
                graded: self.graded,
                correct: self.correct,
                covered: self.answered,
            }),
            today_answered: if closed { 0 } else { self.today_answered },
            today_total: if closed { 0 } else { quota },
            end_date: task.end_date,
            revision: self.closed_revision.unwrap_or(task.revision),
            added: if closed { 0 } else { self.added.into() },
            removed: if closed { 0 } else { self.removed.into() },
        }
    }
}

pub(crate) enum WorkScope<'a> {
    Mine {
        v2: bool,
    },
    Filtered {
        ids: &'a [Uuid],
        day: chrono::NaiveDate,
    },
    One(Uuid),
    // The class view must sort by live status and progress before pagination.
    Class {
        member: Uuid,
        ids: &'a [Uuid],
    },
}

// Page before joining the coverage and source aggregates. No per-task round trips.
pub(crate) async fn load(
    tx: &mut Tx<'_>,
    user: Uuid,
    scope: WorkScope<'_>,
    term: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<ClassWork>> {
    let include_v2 = !matches!(scope, WorkScope::Mine { v2: false });
    let (work, member, ids, day) = match scope {
        WorkScope::Mine { .. } => (None, None, None, None),
        WorkScope::Filtered { ids, day } => (None, None, Some(ids), Some(day)),
        WorkScope::One(id) => (Some(id), None, None, None),
        WorkScope::Class { member, ids } => (None, Some(member), Some(ids), None),
    };
    let filtered = day.is_some();
    let day = match day {
        Some(day) => day,
        None => today(tx).await?,
    };
    let rows:Vec<WorkView>=sqlx::query_as("WITH page AS MATERIALIZED (
        SELECT w.* FROM class_works w JOIN class_tasks filter_task ON filter_task.id=w.task_id
        WHERE w.student_id=$1 AND ($9 OR filter_task.assignment_version=1) AND ($2::uuid IS NULL OR w.id=$2) AND strpos(lower(filter_task.name),lower($5))>0
        AND ($6::uuid[] IS NULL OR w.id=ANY($6))
        AND ($2 IS NOT NULL OR w.closed_progress IS NOT NULL OR EXISTS(SELECT FROM class_sources s WHERE s.task_id=w.task_id)
              OR EXISTS(SELECT FROM class_answers a WHERE a.work_id=w.id))
        ORDER BY w.created_at DESC,w.id DESC LIMIT $3 OFFSET $4)
        SELECT t.*,w.id work_id,w.added,w.removed,w.closed_progress,w.closed_revision,w.completed_day,
        CASE WHEN t.ended_at IS NOT NULL THEN COALESCE((SELECT (f.summary->>'invalid_count')::bigint
                FROM class_task_reports f WHERE f.task_id=t.id AND f.scope_id=w.id AND f.revision=t.revision),0)
             WHEN t.assignment_version=2 THEN (SELECT count(*) FROM class_invalid_goals i WHERE i.work_id=w.id) ELSE 0 END AS invalid_count,
        t.assignment_version=2 AND (
            EXISTS (SELECT FROM class_remedies r JOIN class_answers a ON a.id=r.answer_id
                    JOIN class_available_goals g ON g.work_id=r.work_id AND g.goal_id=a.goal_id
                    WHERE r.work_id=w.id AND r.answered_at IS NULL)
            OR EXISTS (SELECT FROM class_remedy_targets e JOIN class_available_goals g ON g.work_id=e.work_id AND g.goal_id=e.goal_id WHERE e.work_id=w.id)
        ) AS has_remedy,
        EXISTS(SELECT FROM teacher_profiles p JOIN users u ON u.id=p.user_id WHERE p.user_id=t.teacher_id
            AND p.verified AND u.status='active' AND NOT EXISTS(SELECT FROM account_deletion_requests d WHERE d.user_id=u.id
                AND d.status='pending' AND d.effective_at<=CASE WHEN $8 THEN transaction_timestamp() ELSE clock_timestamp() END)) active,
        ARRAY(SELECT c.name FROM class_recipients r JOIN class_members m ON m.id=r.member_id JOIN teacher_classes c ON c.id=r.class_id
            WHERE r.work_id=w.id AND m.status='approved' AND ($7::uuid IS NULL OR m.id=$7) ORDER BY c.name,c.id) class_names,
        v.total,v.answered,v.correct,v.graded,v.today_answered,src.*,
        EXISTS(SELECT FROM class_available_goals g WHERE g.work_id=w.id AND NOT EXISTS(
            SELECT FROM class_answers a WHERE a.work_id=w.id AND a.goal_id=g.goal_id)) AS can_continue
        FROM page w JOIN class_tasks t ON t.id=w.task_id JOIN class_coverage v ON v.work_id=w.id
        CROSS JOIN LATERAL (SELECT count(*) source_count,COALESCE(bool_or(NOT allowed),false) blocked,
            COALESCE(array_agg(name ORDER BY position) FILTER(WHERE allowed),ARRAY[]::text[]) wordlists
            FROM class_work_sources s WHERE s.work_id=w.id) src ORDER BY w.created_at DESC,w.id DESC")
        .bind(user).bind(work).bind(limit).bind(offset).bind(term).bind(ids).bind(member).bind(filtered).bind(include_v2).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    Ok(rows.into_iter().map(|r| r.project(day)).collect())
}

pub(crate) async fn view(tx: &mut Tx<'_>, user: Uuid, id: Uuid) -> Result<ClassWork> {
    load(tx, user, WorkScope::One(id), "", 1, 0)
        .await?
        .pop()
        .ok_or_else(missing)
}
pub(super) async fn work(
    state: &AppState,
    auth: &AuthUser,
    query: ClassWorkQuery,
    v2: bool,
) -> Result<ClassWorks> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let settings = repository::learner(&mut tx, auth).await?;
    // Admission may have raced the profile trigger. Only repair still-active fixed grants.
    sqlx::query(
        "UPDATE class_works w SET profile=$2 FROM class_tasks t
        WHERE w.student_id=$1 AND w.profile IS NULL AND w.closed_progress IS NULL
        AND t.id=w.task_id AND t.kind='fixed'",
    )
    .bind(auth.subject)
    .bind(format!(
        "{}/{}",
        settings.cefr_level, settings.english_variant
    ))
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let search = ClassSearch {
        q: query.q,
        page: query.page,
        page_size: query.page_size,
    };
    let (term, limit, offset) = search.params()?;
    // Commit the fixed-task profile repair before opening the read snapshot.
    // Even unfiltered counts and pages must see the same set of recipients.
    tx.commit().await.map_err(AppError::internal)?;
    let mut tx = super::student::snapshot(state, auth).await?;
    if let Some(history) = query.history {
        let day = today(&mut tx).await?;
        let ids = task_ids_by_history(&mut tx, auth.subject, term, day, history, v2).await?;
        let total = ids.len() as i64;
        let page: Vec<_> = ids
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        let items = load(
            &mut tx,
            auth.subject,
            WorkScope::Filtered { ids: &page, day },
            "",
            limit,
            0,
        )
        .await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(ClassWorks { items, total });
    }
    let total=sqlx::query_scalar("SELECT count(*) FROM class_works w JOIN class_tasks t ON t.id=w.task_id WHERE w.student_id=$1 AND ($3 OR t.assignment_version=1) AND strpos(lower(t.name),lower($2))>0
        AND (w.closed_progress IS NOT NULL OR EXISTS(SELECT FROM class_sources s WHERE s.task_id=w.task_id)
              OR EXISTS(SELECT FROM class_answers a WHERE a.work_id=w.id))")
        .bind(auth.subject).bind(term).bind(v2).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    let items = load(
        &mut tx,
        auth.subject,
        WorkScope::Mine { v2 },
        term,
        limit,
        offset,
    )
    .await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(ClassWorks { items, total })
}

// Match the terminal cases and ordering in WorkView::project: closure wins;
// otherwise a paused task is not historical even if its deadline has passed.
pub(crate) async fn task_ids_by_history(
    tx: &mut Tx<'_>,
    student: Uuid,
    term: &str,
    day: chrono::NaiveDate,
    history: bool,
    v2: bool,
) -> Result<Vec<Uuid>> {
    sqlx::query_scalar("SELECT w.id FROM class_works w JOIN class_tasks t ON t.id=w.task_id
        WHERE w.student_id=$1 AND ($5 OR t.assignment_version=1) AND strpos(lower(t.name),lower($2))>0
        AND (w.closed_progress IS NOT NULL OR EXISTS(SELECT FROM class_sources s WHERE s.task_id=w.task_id)
             OR EXISTS(SELECT FROM class_answers a WHERE a.work_id=w.id))
        AND $4 = (
            w.closed_progress IS NOT NULL OR t.ended_at IS NOT NULL
            OR (t.assignment_version=2 AND (w.completed_day IS NOT NULL OR COALESCE(t.end_date<$3,false)
                 OR EXISTS (SELECT FROM class_partial_works p WHERE p.work_id=w.id)))
            OR NOT EXISTS(SELECT FROM class_recipients r JOIN class_members m ON m.id=r.member_id
                WHERE r.work_id=w.id AND m.status='approved')
            OR (EXISTS(SELECT FROM class_sources s WHERE s.task_id=w.task_id)
                AND EXISTS(SELECT FROM teacher_profiles p JOIN users u ON u.id=p.user_id
                    WHERE p.user_id=t.teacher_id AND p.verified AND u.status='active'
                    AND NOT EXISTS(SELECT FROM account_deletion_requests d WHERE d.user_id=u.id
                        AND d.status='pending' AND d.effective_at<=transaction_timestamp()))
                AND (COALESCE(t.end_date<$3,false) OR EXISTS(SELECT FROM class_coverage v
                    WHERE v.work_id=w.id AND v.total>0 AND v.answered=v.total))))
        ORDER BY w.created_at DESC,w.id DESC")
        .bind(student).bind(term).bind(day).bind(history).bind(v2)
        .fetch_all(&mut **tx).await.map_err(AppError::internal)
}

pub(super) async fn candidate(
    tx: &mut Tx<'_>,
    task: &Task,
    work: Uuid,
    previous: Option<Uuid>,
) -> Result<Option<Goal>> {
    Ok(select_candidate(tx, task, work, previous).await?.0)
}

async fn select_candidate(
    tx: &mut Tx<'_>,
    task: &Task,
    work: Uuid,
    previous: Option<Uuid>,
) -> Result<(Option<Goal>, bool)> {
    let mut position = -1;
    let batch = if task.question_types.is_some() && previous.is_none() {
        32i64
    } else {
        1
    };
    loop {
        let selected: Vec<Goal> = sqlx::query_as(
            "SELECT g.* FROM class_available_goals live JOIN class_goals g ON g.id=live.goal_id
             LEFT JOIN class_answers a ON a.goal_id=g.id AND a.work_id=live.work_id
             WHERE live.work_id=$1 AND (($2::uuid IS NULL AND a.id IS NULL) OR g.id=$2)
               AND g.position>$3 ORDER BY g.position LIMIT $4",
        )
        .bind(work)
        .bind(previous)
        .bind(position)
        .bind(batch)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if selected.is_empty() {
            return Ok((None, position >= 0));
        }
        let mut ids: Vec<_> = selected
            .iter()
            .flat_map(|goal| {
                goal.entry_id.into_iter().chain(
                    goal.exercise
                        .answer
                        .multi_select
                        .iter()
                        .flat_map(|multi| multi.options.iter().map(|o| o.source.entry_id)),
                )
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let publications = if ids.is_empty() {
            HashMap::new()
        } else {
            read_learning_in(tx, &ids).await?
        };
        let choices: Vec<_> = if task.question_types.is_some() {
            selected
                .iter()
                .filter_map(|g| g.exercise.answer.choice.as_ref().map(|c| &c.content))
                .collect()
        } else {
            Vec::new()
        };
        let mut validated = if let Some(first) = choices.first() {
            crate::question_bank::source::batch_validity(tx, &choices, &first.answer_profile)
                .await?
        } else {
            Vec::new()
        }
        .into_iter();
        let clips: Vec<_> = selected
            .iter()
            .filter(|g| g.exercise.answer.dictation.is_some())
            .filter_map(|g| g.exercise.publication_id)
            .collect();
        let playable = if !clips.is_empty() {
            let variant = super::sources::settings(&selected[0].profile)?.english_variant;
            dictation::playable_batch(tx, &clips, if variant == "BrE" { "uk" } else { "us" })
                .await?
        } else {
            Default::default()
        };
        for mut goal in selected {
            if let Some(clip) = &goal.exercise.answer.dictation
                && (!dictation::valid(&goal.exercise.prompt, &goal.exercise.answer)
                    || !goal
                        .exercise
                        .publication_id
                        .is_some_and(|p| playable.contains(&(p, clip.clone()))))
            {
                if previous.is_some() {
                    return Ok((None, true));
                }
                position = goal.position;
                continue;
            }
            let choice_valid =
                if task.question_types.is_some() && goal.exercise.answer.choice.is_some() {
                    Some(validated.next().expect("validated one result per choice"))
                } else {
                    None
                };
            if usable_candidate(tx, &mut goal, &publications, choice_valid).await? {
                return Ok((Some(goal), position >= 0));
            }
            if previous.is_some() {
                return Ok((None, true));
            }
            position = goal.position;
        }
    }
}

async fn usable_candidate(
    tx: &mut Tx<'_>,
    g: &mut Goal,
    publications: &HashMap<Uuid, CurrentPublication>,
    choice_valid: Option<bool>,
) -> Result<bool> {
    if g.entry_id.is_some_and(|id| {
        !publications.get(&id).is_some_and(|p| {
            p.teaching_eligible
                && Some(p.archive_generation) == g.archive_generation
                && ((g.exercise.answer.translation.is_none()
                    && g.exercise.answer.dictation.is_none())
                    || p.is_next)
        })
    }) {
        return Ok(false);
    }
    if choice_valid == Some(false) {
        return Ok(false);
    }
    if choice_valid.is_none()
        && let Some(choice) = &g.exercise.answer.choice
        && let Err(err) = crate::question_bank::source::validate_question(tx, &choice.content).await
    {
        if err.code() != crate::error::ErrorCode::LearningRunUnavailable {
            return Err(err);
        }
        // Only legacy mixed tasks have a validated spelling fallback.
        g.exercise.answer.choice = None;
    }
    if g.exercise
        .answer
        .multi_select
        .as_ref()
        .is_some_and(|multi| {
            multi.options.iter().any(|o| {
                !publications.get(&o.source.entry_id).is_some_and(|p| {
                    p.teaching_eligible && p.publication_id == o.source.publication_id
                })
            })
        })
    {
        return Ok(false);
    }
    if g.exercise.answer.follow_along.is_some()
        && crate::follow_along::source::frozen_audio_key(tx, &speech_question(g, g.id)?)
            .await?
            .is_none()
    {
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn question_id(
    work_id: Uuid,
    task: &Task,
    goal: &Goal,
    day: chrono::NaiveDate,
) -> Result<Uuid> {
    // A pending translation is not a fresh first attempt after a day change.
    // Keep its identity while the reviewer is running or a rewrite is due.
    let translation = task.assignment_version == 2 && goal.exercise.answer.translation.is_some();
    let day = (task.kind == "daily" && !translation).then_some(day);
    let hash = if task.question_types.is_some() {
        hash_json(&(
            work_id,
            goal.id,
            goal.exercise.class_question_type(),
            task.scope_revision,
            day,
        ))?
    } else {
        hash_json(&(
            work_id,
            goal.id,
            goal.exercise.answer.choice.is_some(),
            task.scope_revision,
            day,
        ))?
    };
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    Ok(Uuid::from_bytes(bytes))
}

pub(crate) async fn speech_attempt_context<'a>(
    state: &'a AppState,
    auth: &AuthUser,
    work_id: Uuid,
    question: Uuid,
    v2: bool,
    remedy: bool,
) -> Result<(Tx<'a>, crate::follow_along::source::Question, String)> {
    use crate::{error::ErrorCode, follow_along::service::changed as speech_changed};
    let speech_conflict = |error: AppError| {
        if error.code() == ErrorCode::RevisionConflict {
            speech_changed()
        } else {
            error
        }
    };
    let (mut tx, task, work, day) = begin_answer(state, auth, work_id, v2)
        .await
        .map_err(speech_conflict)?;
    if task.question_types.is_none() {
        return Err(speech_changed());
    }
    let goal = if remedy {
        super::remedies::goal(&mut tx, &task, &work, question, false).await
    } else {
        current_goal(&mut tx, &task, &work, day, question).await
    }
    .map_err(speech_conflict)?;
    let q = speech_question(&goal, question).map_err(speech_conflict)?;
    let key = crate::follow_along::source::frozen_audio_key(&mut tx, &q)
        .await?
        .ok_or_else(speech_changed)?;
    Ok((tx, q, key))
}

pub(super) fn speech_question(
    goal: &Goal,
    id: Uuid,
) -> Result<crate::follow_along::source::Question> {
    let prompt = goal
        .exercise
        .answer
        .follow_along
        .as_ref()
        .ok_or_else(changed)?;
    Ok(prompt.question(
        id,
        goal.position + 1,
        goal.entry_id.ok_or_else(changed)?,
        *goal.memberships.first().ok_or_else(changed)?,
    ))
}

pub(super) async fn exercise_view(
    tx: &mut Tx<'_>,
    goal: &Goal,
    work: Uuid,
    id: Uuid,
    configured: bool,
    can_skip: Option<bool>,
) -> Result<ClassExercise> {
    let exercise = &goal.exercise;
    let snapshot = &exercise.answer;
    let kind = configured.then(|| exercise.class_question_type());
    let meaning_choice = if !snapshot.custom_options.is_empty() {
        Some(LearningMeaningChoice {
            custom: Some(true),
            usage: None,
            spelling: snapshot.answers.first().ok_or_else(changed)?.clone(),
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
    } else {
        snapshot
            .choice
            .as_ref()
            .filter(|_| kind == Some(Kind::SingleChoice))
            .map(|choice| {
                Ok::<_, AppError>(LearningMeaningChoice {
                    custom: None,
                    usage: None,
                    spelling: choice.content.target.spelling.clone(),
                    options: choice
                        .options
                        .iter()
                        .map(|o| {
                            Ok(LearningMeaningOption {
                                pos_label: None,
                                option_id: o.option_id.clone(),
                                definition: choice.definition_for(o)?.into(),
                            })
                        })
                        .collect::<Result<_>>()?,
                })
            })
            .transpose()?
    };
    let multi_select = snapshot
        .multi_select
        .as_ref()
        .map(|multi| LearningMultiSelect {
            text: multi.prompt.clone(),
            list_scoped: multi.list_scoped.then_some(true),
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
    let follow_along = if kind == Some(Kind::FollowAlong) {
        let q = speech_question(goal, id)?;
        let available = crate::follow_along::source::frozen_audio_key(tx, &q)
            .await?
            .is_some();
        Some(q.view(available).into())
    } else {
        None
    };
    let translation = if let Some(example) = &snapshot.translation {
        let progress = super::translation::progress(tx, work, id).await?;
        Some(progress.view(example, Utc::now()))
    } else {
        None
    };
    Ok(ClassExercise {
        can_skip,
        id,
        question_type: kind,
        definition: if kind.is_none() || matches!(kind, Some(Kind::Spelling | Kind::Dictation)) {
            exercise.prompt.definition.clone()
        } else {
            String::new()
        },
        part_of_speech: exercise.prompt.part_of_speech.clone(),
        options: if configured {
            vec![]
        } else {
            snapshot.choice.as_ref().map_or_else(Vec::new, |c| {
                c.options.iter().map(|o| o.spelling.clone()).collect()
            })
        },
        meaning_choice,
        multi_select,
        follow_along,
        translation,
    })
}

pub(super) async fn next(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    capable: bool,
    v2: bool,
) -> Result<ClassTurn> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    repository::learner(&mut tx, auth).await?;
    let task = lock(&mut tx, auth.subject, id, false).await?;
    require_version(&task, v2)?;
    let day = today(&mut tx).await?;
    let mut work = view(&mut tx, auth.subject, id).await?;
    let mut question = None;
    if work.status == "ready" {
        let configured = task.question_types.is_some();
        if configured && !capable {
            return Err(AppError::conflict(
                crate::error::ErrorCode::LearningRunUnavailable,
                None,
                "请更新客户端后继续班级练习",
            ));
        }
        let (goal, blocked) = select_candidate(&mut tx, &task, id, None).await?;
        work.blocked |= blocked;
        if let Some(g) = goal {
            let can_skip =
                if task.assignment_version == 2 && g.exercise.answer.follow_along.is_some() {
                    Some(skip_allowed(&mut tx, &task, id, g.id).await?)
                } else {
                    None
                };
            question = Some(
                exercise_view(
                    &mut tx,
                    &g,
                    id,
                    question_id(id, &task, &g, day)?,
                    configured,
                    can_skip,
                )
                .await?,
            );
        } else {
            work.blocked = true;
            work.status = "paused".into();
        }
    }
    if question.is_some() {
        sqlx::query("UPDATE class_works SET started_at=clock_timestamp() WHERE id=$1 AND
             (started_at IS NULL OR ($2 AND (started_at AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date <
             (statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date))")
            .bind(id).bind(task.kind=="daily").execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    if task.kind == "daily" && day != today(&mut tx).await? {
        return Err(changed());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(ClassTurn { work, question })
}

pub(super) fn result(
    g: &Goal,
    configured: bool,
    correct: bool,
    graded: bool,
    skipped: Option<bool>,
) -> Result<ClassAnswer> {
    let a = &g.exercise.answer;
    let answer = match (&a.choice, &a.multi_select) {
        (Some(choice), _) => {
            let option = choice
                .options
                .iter()
                .find(|o| o.option_id == choice.correct_option_id)
                .ok_or_else(changed)?;
            if configured {
                choice.definition_for(option)?.to_owned()
            } else {
                option.spelling.clone()
            }
        }
        (_, Some(multi)) => multi
            .options
            .iter()
            .filter(|o| o.correct)
            .map(|o| o.definition.as_str())
            .collect::<Vec<_>>()
            .join(" / "),
        _ if !a.custom_options.is_empty() => a
            .custom_word
            .as_ref()
            .ok_or_else(changed)?
            .definition
            .clone(),
        _ => a.answers.join(" / "),
    };
    Ok(ClassAnswer {
        skipped,
        correct,
        answer,
        graded: configured.then_some(graded),
    })
}

pub(super) fn require_version(task: &Task, v2: bool) -> Result<()> {
    if !v2 && task.assignment_version == 2 {
        return Err(AppError::conflict(
            crate::error::ErrorCode::LearningRunUnavailable,
            None,
            "请更新客户端后继续班级练习",
        ));
    }
    Ok(())
}

async fn skip_allowed(tx: &mut Tx<'_>, task: &Task, work: Uuid, current: Uuid) -> Result<bool> {
    let minimum = task
        .minimum_counts
        .get("follow_along")
        .copied()
        .unwrap_or(0);
    if minimum == 0 {
        return Ok(true);
    }
    // A submitted, ungraded but audible attempt counts. Canceled and silent
    // attempts cannot get into class_answers. A skipped one is never evidence.
    let available:i64=sqlx::query_scalar(
        "SELECT count(*) FROM class_works w JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
         LEFT JOIN class_answers a ON a.work_id=w.id AND a.goal_id=g.id
         WHERE w.id=$1 AND g.id<>$2 AND g.exercise->'answer' ? 'follow_along'
         AND (NOT a.skipped OR (a.id IS NULL AND NOT EXISTS (
             SELECT FROM class_invalid_goals i WHERE i.work_id=w.id AND i.goal_id=g.id)))")
        .bind(work).bind(current).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    Ok(available >= minimum)
}

pub(super) async fn begin_answer<'a>(
    state: &'a AppState,
    auth: &AuthUser,
    id: Uuid,
    v2: bool,
) -> Result<(Tx<'a>, Task, ClassWork, chrono::NaiveDate)> {
    begin_submission(state, auth, id, v2, false).await
}

pub(super) async fn begin_submission<'a>(
    state: &'a AppState,
    auth: &AuthUser,
    id: Uuid,
    v2: bool,
    settling: bool,
) -> Result<(Tx<'a>, Task, ClassWork, chrono::NaiveDate)> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(auth.subject)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    repository::learner(&mut tx, auth).await?;
    let task = lock(&mut tx, auth.subject, id, true).await?;
    require_version(&task, v2)?;
    let day = today(&mut tx).await?;
    let work = view(&mut tx, auth.subject, id).await?;
    // A previously admitted reviewer can settle the exact pending submission
    // after closure. No request can use this branch to read a question.
    if settling
        && task.assignment_version == 2
        && !work.class_names.is_empty()
        && (task.ended_at.is_some() || (task.expired(day) && !work.wordlists.is_empty()))
    {
        return Ok((tx, task, work, day));
    }
    if work.class_names.is_empty()
        || work.wordlists.is_empty()
        || task.ended_at.is_some()
        || (task.assignment_version == 2
            && (task.expired(day) || task.scheduled(day) || work.status == "partial"))
    {
        return Err(changed());
    }
    Ok((tx, task, work, day))
}
pub(super) async fn answer(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    input: ClassResponse,
    v2: bool,
) -> Result<ClassAnswer> {
    let (mut tx, task, work, day) = begin_answer(state, auth, id, v2).await?;
    let configured = task.question_types.is_some();
    let hash = hash_json(&input)?;
    let skipped = (task.assignment_version == 2).then_some(input.skip.unwrap_or(false));
    if let Some((goal,prior,correct,graded))=sqlx::query_as::<_,(Uuid,Vec<u8>,bool,bool)>("SELECT goal_id,request_hash,correct,graded FROM class_answers WHERE work_id=$1 AND request_key=$2")
        .bind(id).bind(input.idempotency_key).fetch_optional(&mut *tx).await.map_err(AppError::internal)?{
        if prior!=hash{return Err(changed())}
        let g=candidate(&mut tx,&task,id,Some(goal)).await?.ok_or_else(changed)?;
        return result(&g,configured,correct,graded,skipped);
    }
    let g = current_goal(&mut tx, &task, &work, day, input.question_id).await?;
    let (kind, correct, graded) = grade(&mut tx, &task, &work, &g, &input, false).await?;
    save_answer(
        &mut tx,
        state,
        auth,
        &task,
        &work,
        &g,
        AnswerRecord {
            key: input.idempotency_key,
            hash,
            day,
            kind,
            correct,
            graded,
            skipped: skipped.unwrap_or(false),
            reviewed: false,
        },
    )
    .await?;
    tx.commit().await.map_err(AppError::internal)?;
    result(&g, configured, correct, graded, skipped)
}

pub(super) async fn grade(
    tx: &mut Tx<'_>,
    task: &Task,
    work: &ClassWork,
    g: &Goal,
    input: &ClassResponse,
    remedy: bool,
) -> Result<(&'static str, bool, bool)> {
    let snapshot = &g.exercise.answer;
    let configured = task.question_types.is_some();
    let skip = input.skip.unwrap_or(false);
    if skip
        && (task.assignment_version != 2
            || snapshot.follow_along.is_none()
            || input.follow_along_attempt_id.is_some())
    {
        return Err(invalid("只能在允许跳过的跟读题中选择跳过"));
    }
    Ok(match g.exercise.class_question_type() {
        Kind::MultiSelect if input.answer.is_empty() && input.follow_along_attempt_id.is_none() => {
            (
                "multi_select",
                snapshot
                    .multi_select
                    .as_ref()
                    .ok_or_else(changed)?
                    .grade(input.selected_option_ids.as_deref().unwrap_or_default())?,
                true,
            )
        }
        Kind::FollowAlong if input.answer.is_empty() && input.selected_option_ids.is_none() => {
            let mut confirmed = false;
            if let Some(attempt_id) = input.follow_along_attempt_id {
                use crate::follow_along::{
                    dto::FollowAlongOutcome, service::saved_attempt, source::frozen_audio_key,
                };
                let question = speech_question(g, input.question_id)?;
                frozen_audio_key(tx, &question).await?.ok_or_else(changed)?;
                let outcome = saved_attempt(tx, question.id, attempt_id)
                    .await?
                    .filter(|row| !row.canceled)
                    .and_then(|row| row.outcome)
                    .ok_or_else(changed)?;
                match outcome {
                    FollowAlongOutcome::Confirmed => confirmed = true,
                    FollowAlongOutcome::Uncertain => {}
                    FollowAlongOutcome::NoSpeech => return Err(changed()),
                }
            } else if task.assignment_version == 2
                && (!skip || remedy || !skip_allowed(tx, task, work.id, g.id).await?)
            {
                return Err(AppError::conflict(
                    crate::error::ErrorCode::RevisionConflict,
                    None,
                    "请提交本题的有效跟读录音",
                ));
            }
            ("follow_along", confirmed, confirmed)
        }
        Kind::SingleChoice
            if input.selected_option_ids.is_none() && input.follow_along_attempt_id.is_none() =>
        {
            if !snapshot.custom_options.is_empty() {
                let membership = *g.memberships.first().ok_or_else(changed)?;
                return Ok((
                    "choice",
                    custom::grade_class(snapshot, membership, &input.answer)?,
                    true,
                ));
            }
            let option_id = if configured {
                input.answer.as_str()
            } else {
                &snapshot
                    .choice
                    .as_ref()
                    .ok_or_else(changed)?
                    .options
                    .iter()
                    .find(|o| o.spelling == input.answer)
                    .ok_or_else(|| invalid("请重新选择答案"))?
                    .option_id
            };
            (
                "choice",
                crate::question_bank::learning::grade(snapshot, option_id)?.1,
                true,
            )
        }
        Kind::Dictation
            if input.selected_option_ids.is_none() && input.follow_along_attempt_id.is_none() =>
        {
            let permitted: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM class_dictation_playbacks
                WHERE question_id=$1 AND work_id=$2 AND goal_id=$3 AND (remedy_id IS NOT NULL)=$4)",
            )
            .bind(input.question_id)
            .bind(work.id)
            .bind(g.id)
            .bind(remedy)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?;
            if !permitted {
                return Err(AppError::conflict(
                    crate::error::ErrorCode::RevisionConflict,
                    None,
                    "请先播放本题听写录音",
                ));
            }
            (
                "dictation",
                question::grade_spelling(snapshot, &input.answer)?.1,
                true,
            )
        }
        Kind::Spelling
            if input.selected_option_ids.is_none() && input.follow_along_attempt_id.is_none() =>
        {
            (
                "spelling",
                question::grade_spelling(snapshot, &input.answer)?.1,
                true,
            )
        }
        _ => return Err(invalid("作答格式与当前题型不符")),
    })
}

pub(super) async fn current_goal(
    tx: &mut Tx<'_>,
    task: &Task,
    work: &ClassWork,
    day: chrono::NaiveDate,
    question: Uuid,
) -> Result<Goal> {
    if work.status != "ready" || task.expired(day) || task.scheduled(day) {
        return Err(changed());
    }
    let goal = candidate(tx, task, work.id, None)
        .await?
        .ok_or_else(changed)?;
    if question != question_id(work.id, task, &goal, day)? {
        return Err(changed());
    }
    Ok(goal)
}

pub(super) struct AnswerRecord {
    pub key: Uuid,
    pub hash: Vec<u8>,
    pub day: chrono::NaiveDate,
    pub kind: &'static str,
    pub correct: bool,
    pub graded: bool,
    pub skipped: bool,
    pub reviewed: bool,
}

pub(super) async fn save_answer(
    tx: &mut Tx<'_>,
    state: &AppState,
    auth: &AuthUser,
    task: &Task,
    work: &ClassWork,
    g: &Goal,
    record: AnswerRecord,
) -> Result<()> {
    let id = work.id;
    let snapshot = &g.exercise.answer;
    let AnswerRecord {
        key,
        hash,
        day,
        kind,
        correct,
        graded,
        skipped,
        reviewed,
    } = record;
    let answer_id = Uuid::now_v7();
    sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type,graded,skipped)
      VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)").bind(answer_id).bind(id).bind(g.id).bind(&g.unit_key).bind(key)
        .bind(hash).bind(day).bind(correct).bind(kind).bind(graded).bind(skipped).execute(&mut **tx).await.map_err(AppError::internal)?;
    // Public study facts may contribute to the learner's own wordlist. Private classroom grants never do.
    sqlx::query("INSERT INTO class_progress_sources(answer_id,wordlist_id,membership,public_generation,custom_word)
        SELECT $1,s.wordlist_id,x.membership,CASE WHEN w.owner_user_id=$5 THEN NULL ELSE s.public_generation END,$6
        FROM unnest($2::uuid[],$3::uuid[]) x(list_id,membership) JOIN class_source_access s ON s.wordlist_id=x.list_id
        JOIN wordlists w ON w.id=s.wordlist_id WHERE s.task_id=$4 AND s.available AND s.public_generation IS NOT NULL")
        .bind(answer_id).bind(&g.sources).bind(&g.memberships).bind(task.id).bind(auth.subject)
        .bind(snapshot.custom_word.as_ref().map(sqlx::types::Json)).execute(&mut **tx).await.map_err(AppError::internal)?;
    if state.learning_memory_enabled && kind == "spelling" && g.entry_id.is_some() {
        remember(tx, auth, answer_id, g).await?;
    }
    let finished = work.progress.answered + 1 == work.progress.total && task.kind != "fixed";
    if finished && task.assignment_version == 2 {
        sqlx::query("UPDATE class_works SET completed_day=$2 WHERE id=$1")
            .bind(id)
            .bind(day)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    if finished
        || task.ended_at.is_some()
        || (reviewed && task.expired(today(tx).await?))
        || (task.assignment_version == 2
            && work.invalid_count.unwrap_or_default() > 0
            && work.progress.answered + 1 + work.invalid_count.unwrap_or_default()
                == work.progress.total)
    {
        reports::finish(tx, task, id).await?;
    }
    repository::learner(tx, auth).await?;
    if !reviewed
        && (task.kind == "daily" || task.assignment_version == 2)
        && today(tx).await? != day
    {
        return Err(changed());
    }
    Ok(())
}

async fn remember(tx: &mut Tx<'_>, auth: &AuthUser, answer: Uuid, g: &Goal) -> Result<()> {
    use crate::learning_memory::{SpellingSource, record_spelling};
    let Some(entry) = g.entry_id else {
        return Ok(());
    };
    let mut sources = sqlx::query_as::<_,(Uuid,Uuid,Option<i64>)>(
        "SELECT s.wordlist_id,s.membership,s.public_generation FROM class_progress_sources s
        JOIN wordlist_items i ON i.wordlist_id=s.wordlist_id AND i.learning_membership_id=s.membership
        WHERE s.answer_id=$1 AND i.entry_id=$2 ORDER BY s.wordlist_id")
        .bind(answer).bind(entry).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    if sources.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = sources.iter().map(|(id, _, _)| *id).collect();
    let access = repository::sources_for_entries(tx, auth, &ids, &[entry]).await?;
    sources.retain(|&(list, membership, generation)| {
        access
            .lists
            .get(&list)
            .is_some_and(|(_, current)| *current == generation)
            && access.members.get(&(list, entry)) == Some(&membership)
    });
    let Some(&(list, membership, generation)) = sources.first() else {
        return Ok(());
    };
    let q = repository::QuestionRow {
        adaptive_result: None,
        feedback_pending: false,
        id: g.id,
        position: g.position,
        entry_id: g.entry_id,
        publication_id: g.exercise.publication_id,
        entry_archive_generation: g.archive_generation,
        pos_id: g.exercise.pos_id,
        sense_id: g.exercise.sense_id,
        source_wordlist_id: list,
        source_membership_id: membership,
        source_public_generation: generation,
        prompt_snapshot: serde_json::to_value(&g.exercise.prompt).map_err(AppError::internal)?,
        answer_snapshot: serde_json::to_value(&g.exercise.answer).map_err(AppError::internal)?,
        translation_progress: None,
        spelling_hint_seen: false,
        custom_item_id: None,
        cycle_unit_id: None,
        practice_kind: "new".into(),
    };
    record_spelling(
        tx,
        auth.subject,
        &q,
        answer,
        &access,
        SpellingSource::Classroom(super::sources::settings(&g.profile)?, &sources),
    )
    .await
}
