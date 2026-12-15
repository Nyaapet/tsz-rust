//! A learner gets a single execution per assignment. Access is the union of the
//! original, still-active recipient episodes. The browser never submits a score.
use super::{
    common::*,
    model::*,
    reports::{self, Task},
    sources::Goal,
};
use crate::{
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{question, repository},
    platform::hash_json,
    state::AppState,
};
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
    today_answered: i64,
    added: i32,
    removed: i32,
    closed_progress: Option<sqlx::types::Json<ClassProgress>>,
    closed_revision: Option<i64>,
}

impl WorkView {
    fn project(self, day: chrono::NaiveDate) -> ClassWork {
        let task = self.task;
        let closed = self.closed_progress.is_some() || self.class_names.is_empty();
        let quota = task.quota(self.total, self.answered, self.today_answered);
        let status = if closed {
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
        ClassWork {
            id: self.work_id,
            name: task.name,
            kind: task.kind,
            class_names: self.class_names,
            status: status.into(),
            blocked: !closed
                && (self.blocked || (self.answered < self.total && !self.can_continue)),
            wordlists: if self.active && !closed {
                self.wordlists
            } else {
                vec![]
            },
            progress: self.closed_progress.map(|p| p.0).unwrap_or(ClassProgress {
                total: self.total,
                answered: self.answered,
                graded: self.answered,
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

pub(super) enum WorkScope<'a> {
    Mine,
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
pub(super) async fn load(
    tx: &mut Tx<'_>,
    user: Uuid,
    scope: WorkScope<'_>,
    term: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<ClassWork>> {
    let (work, member, ids, day) = match scope {
        WorkScope::Mine => (None, None, None, None),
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
        WHERE w.student_id=$1 AND ($2::uuid IS NULL OR w.id=$2) AND strpos(lower(filter_task.name),lower($5))>0
        AND ($6::uuid[] IS NULL OR w.id=ANY($6))
        AND ($2 IS NOT NULL OR w.closed_progress IS NOT NULL OR EXISTS(SELECT FROM class_sources s WHERE s.task_id=w.task_id)
              OR EXISTS(SELECT FROM class_answers a WHERE a.work_id=w.id))
        ORDER BY w.created_at DESC,w.id DESC LIMIT $3 OFFSET $4)
        SELECT t.*,w.id work_id,w.added,w.removed,w.closed_progress,w.closed_revision,
        EXISTS(SELECT FROM teacher_profiles p JOIN users u ON u.id=p.user_id WHERE p.user_id=t.teacher_id
            AND p.verified AND u.status='active' AND NOT EXISTS(SELECT FROM account_deletion_requests d WHERE d.user_id=u.id
                AND d.status='pending' AND d.effective_at<=CASE WHEN $8 THEN transaction_timestamp() ELSE clock_timestamp() END)) active,
        ARRAY(SELECT c.name FROM class_recipients r JOIN class_members m ON m.id=r.member_id JOIN teacher_classes c ON c.id=r.class_id
            WHERE r.work_id=w.id AND m.status='approved' AND ($7::uuid IS NULL OR m.id=$7) ORDER BY c.name,c.id) class_names,
        v.total,v.answered,v.correct,v.today_answered,src.*,
        EXISTS(SELECT FROM class_available_goals g WHERE g.work_id=w.id AND NOT EXISTS(
            SELECT FROM class_answers a WHERE a.work_id=w.id AND a.goal_id=g.goal_id)) AS can_continue
        FROM page w JOIN class_tasks t ON t.id=w.task_id JOIN class_coverage v ON v.work_id=w.id
        CROSS JOIN LATERAL (SELECT count(*) source_count,COALESCE(bool_or(NOT allowed),false) blocked,
            COALESCE(array_agg(name ORDER BY position) FILTER(WHERE allowed),ARRAY[]::text[]) wordlists
            FROM class_work_sources s WHERE s.work_id=w.id) src ORDER BY w.created_at DESC,w.id DESC")
        .bind(user).bind(work).bind(limit).bind(offset).bind(term).bind(ids).bind(member).bind(filtered).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    Ok(rows.into_iter().map(|r| r.project(day)).collect())
}

async fn view(tx: &mut Tx<'_>, user: Uuid, id: Uuid) -> Result<ClassWork> {
    load(tx, user, WorkScope::One(id), "", 1, 0)
        .await?
        .pop()
        .ok_or_else(missing)
}
pub(super) async fn work(
    state: &AppState,
    auth: &AuthUser,
    query: ClassWorkQuery,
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
    if let Some(history) = query.history {
        // Commit the fixed-task profile repair before opening the read snapshot.
        tx.commit().await.map_err(AppError::internal)?;
        let mut tx = task_list_snapshot(&state.pool).await?;
        repository::learner(&mut tx, auth).await?;
        let day = today(&mut tx).await?;
        let ids = task_ids_by_history(&mut tx, auth.subject, term, day, history).await?;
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
    let total=sqlx::query_scalar("SELECT count(*) FROM class_works w JOIN class_tasks t ON t.id=w.task_id WHERE w.student_id=$1 AND strpos(lower(t.name),lower($2))>0
        AND (w.closed_progress IS NOT NULL OR EXISTS(SELECT FROM class_sources s WHERE s.task_id=w.task_id)
              OR EXISTS(SELECT FROM class_answers a WHERE a.work_id=w.id))")
        .bind(auth.subject).bind(term).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    let items = load(&mut tx, auth.subject, WorkScope::Mine, term, limit, offset).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(ClassWorks { items, total })
}

// Match the terminal cases and ordering in WorkView::project: closure wins;
// otherwise a paused task is not historical even if its deadline has passed.
async fn task_ids_by_history(
    tx: &mut Tx<'_>,
    student: Uuid,
    term: &str,
    day: chrono::NaiveDate,
    history: bool,
) -> Result<Vec<Uuid>> {
    sqlx::query_scalar("SELECT w.id FROM class_works w JOIN class_tasks t ON t.id=w.task_id
        WHERE w.student_id=$1 AND strpos(lower(t.name),lower($2))>0
        AND (w.closed_progress IS NOT NULL OR EXISTS(SELECT FROM class_sources s WHERE s.task_id=w.task_id)
             OR EXISTS(SELECT FROM class_answers a WHERE a.work_id=w.id))
        AND $4 = (
            w.closed_progress IS NOT NULL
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
        .bind(student).bind(term).bind(day).bind(history)
        .fetch_all(&mut **tx).await.map_err(AppError::internal)
}

async fn candidate(tx: &mut Tx<'_>, work: Uuid, previous: Option<Uuid>) -> Result<Option<Goal>> {
    let mut selected: Option<Goal> = sqlx::query_as(
        "SELECT g.* FROM class_available_goals live JOIN class_goals g ON g.id=live.goal_id
        LEFT JOIN class_answers a ON a.goal_id=g.id AND a.work_id=live.work_id
        WHERE live.work_id=$1 AND (($2::uuid IS NULL AND a.id IS NULL) OR g.id=$2)
        ORDER BY g.position LIMIT 1",
    )
    .bind(work)
    .bind(previous)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if let Some(g) = &mut selected {
        if let Some(id) = g.entry_id {
            let access = crate::lexicon::published::read_learning_in(tx, &[id]).await?;
            if !access.get(&id).is_some_and(|p| {
                p.teaching_eligible && Some(p.archive_generation) == g.archive_generation
            }) {
                return Err(changed());
            }
        }
        if let Some(choice) = &g.exercise.answer.choice
            && let Err(err) =
                crate::question_bank::source::validate_question(tx, &choice.content).await
        {
            // Mixed tasks already have a validated spelling fallback. Never send a stale distractor.
            if err.code() != crate::error::ErrorCode::LearningRunUnavailable {
                return Err(err);
            }
            g.exercise.answer.choice = None;
        }
    }
    Ok(selected)
}

fn question_id(
    work_id: Uuid,
    task: &Task,
    goal: Uuid,
    choice: bool,
    day: chrono::NaiveDate,
) -> Result<Uuid> {
    let hash = hash_json(&(
        work_id,
        goal,
        choice,
        task.scope_revision,
        (task.kind == "daily").then_some(day),
    ))?;
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    Ok(Uuid::from_bytes(bytes))
}
pub(super) async fn next(state: &AppState, auth: &AuthUser, id: Uuid) -> Result<ClassTurn> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    repository::learner(&mut tx, auth).await?;
    let task = lock(&mut tx, auth.subject, id, false).await?;
    let day = today(&mut tx).await?;
    let mut work = view(&mut tx, auth.subject, id).await?;
    let mut question = None;
    if work.status == "ready" {
        if let Some(g) = candidate(&mut tx, id, None).await? {
            let exercise = g.exercise.0;
            let options = exercise.answer.choice.map_or_else(Vec::new, |c| {
                c.options.into_iter().map(|o| o.spelling).collect()
            });
            question = Some(ClassExercise {
                id: question_id(id, &task, g.id, !options.is_empty(), day)?,
                definition: exercise.prompt.definition,
                part_of_speech: exercise.prompt.part_of_speech,
                options,
            });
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

fn result(g: &Goal, correct: bool) -> ClassAnswer {
    let a = &g.exercise.answer;
    let word = a
        .choice
        .as_ref()
        .and_then(|c| {
            c.options
                .iter()
                .find(|o| o.option_id == c.correct_option_id)
        })
        .map(|o| o.spelling.clone())
        .unwrap_or_else(|| a.answers.join(" / "));
    ClassAnswer {
        correct,
        answer: word,
    }
}
pub(super) async fn answer(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    input: ClassResponse,
) -> Result<ClassAnswer> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(auth.subject)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    repository::learner(&mut tx, auth).await?;
    let task = lock(&mut tx, auth.subject, id, true).await?;
    let day = today(&mut tx).await?;
    let work = view(&mut tx, auth.subject, id).await?;
    // A paused work can still have a receipt for its last authorised question.
    // The projection strips all sources on revocation; candidate rechecks the exact goal below.
    if work.class_names.is_empty() || work.wordlists.is_empty() {
        return Err(changed());
    }
    let hash = hash_json(&input)?;
    if let Some((goal,prior,correct))=sqlx::query_as::<_,(Uuid,Vec<u8>,bool)>("SELECT goal_id,request_hash,correct FROM class_answers WHERE work_id=$1 AND request_key=$2")
        .bind(id).bind(input.idempotency_key).fetch_optional(&mut *tx).await.map_err(AppError::internal)?{
        if prior!=hash{return Err(changed())}
        let g=candidate(&mut tx,id,Some(goal)).await?.ok_or_else(changed)?;
        return Ok(result(&g,correct));
    }
    if work.status != "ready" {
        return Err(changed());
    }
    let g = candidate(&mut tx, id, None).await?.ok_or_else(changed)?;
    if input.question_id != question_id(id, &task, g.id, g.exercise.answer.choice.is_some(), day)?
        || task.expired(day)
        || task.scheduled(day)
    {
        return Err(changed());
    }
    let snapshot = &g.exercise.answer;
    let (kind, correct) = if let Some(c) = &snapshot.choice {
        let option = c
            .options
            .iter()
            .find(|o| o.spelling == input.answer)
            .ok_or_else(|| invalid("请重新选择答案"))?;
        (
            "choice",
            crate::question_bank::learning::grade(snapshot, &option.option_id)?.1,
        )
    } else {
        (
            "spelling",
            question::grade_spelling(snapshot, &input.answer)?.1,
        )
    };
    let answer_id = Uuid::now_v7();
    sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type)
      VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)").bind(answer_id).bind(id).bind(g.id).bind(&g.unit_key).bind(input.idempotency_key)
        .bind(hash).bind(day).bind(correct).bind(kind).execute(&mut *tx).await.map_err(AppError::internal)?;
    // Public study facts may contribute to the learner's own wordlist. Private classroom grants never do.
    sqlx::query("INSERT INTO class_progress_sources(answer_id,wordlist_id,membership,public_generation,custom_word)
        SELECT $1,s.wordlist_id,x.membership,CASE WHEN w.owner_user_id=$5 THEN NULL ELSE s.public_generation END,$6
        FROM unnest($2::uuid[],$3::uuid[]) x(list_id,membership) JOIN class_source_access s ON s.wordlist_id=x.list_id
        JOIN wordlists w ON w.id=s.wordlist_id WHERE s.task_id=$4 AND s.available AND s.public_generation IS NOT NULL")
        .bind(answer_id).bind(&g.sources).bind(&g.memberships).bind(task.id).bind(auth.subject)
        .bind(snapshot.custom_word.as_ref().map(sqlx::types::Json)).execute(&mut *tx).await.map_err(AppError::internal)?;
    if state.learning_memory_enabled && kind == "spelling" && g.entry_id.is_some() {
        remember(&mut tx, auth, answer_id, &g).await?;
    }
    if work.progress.answered + 1 == work.progress.total && task.kind != "fixed" {
        reports::finish(&mut tx, task.id, id).await?;
    }
    repository::learner(&mut tx, auth).await?;
    if task.kind == "daily" && today(&mut tx).await? != day {
        return Err(changed());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result(&g, correct))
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
