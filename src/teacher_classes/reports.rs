//! All teacher projections start from a class membership episode and a task recipient.
//! They deliberately do not read the student's personal learning totals.
use super::{common::*, model::*, sources};
use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(FromRow)]
struct Row {
    id: Uuid,
    class_id: Uuid,
    student_name: String,
    avatar_url: String,
    joined_at: DateTime<Utc>,
    cefr_level: Option<String>,
    english_variant: Option<String>,
    total: i64,
    answered: i64,
    correct: i64,
    graded: i64,
    today_answered: i64,
}
impl Row {
    fn member(self) -> ClassMember {
        ClassMember {
            id: self.id,
            class_id: self.class_id,
            student_name: self.student_name,
            avatar_url: self.avatar_url,
            joined_at: self.joined_at,
            cefr_level: self.cefr_level,
            english_variant: self.english_variant,
            progress: ClassProgress {
                total: self.total,
                covered: self.answered,
                answered: self.answered,
                graded: self.graded,
                correct: self.correct,
            },
        }
    }
}
const FIELDS: &str =
    "m.id,m.class_id,u.display_name student_name,COALESCE(u.avatar_url,'') avatar_url,m.joined_at,
    s.cefr_level,s.english_variant,COALESCE(v.total,0) total,COALESCE(v.answered,0) answered,
    COALESCE(v.correct,0) correct,COALESCE(v.graded,0) graded,COALESCE(v.today_answered,0) today_answered";
pub(super) async fn members(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    q: MemberQuery,
) -> Result<ClassMembers> {
    let mut tx = teacher(state, owner).await?;
    owned(&mut tx, owner, id, false).await?;
    let search = ClassSearch {
        q: q.q,
        page: q.page,
        page_size: q.page_size,
    };
    let (term, limit, offset) = search.params()?;
    let sort = match q.sort.as_deref().unwrap_or("progress") {
        "progress" => "v.answered::numeric/nullif(v.total,0) DESC NULLS LAST,",
        "accuracy" => "v.correct::numeric/nullif(v.graded,0) DESC NULLS LAST,",
        "answered" => "COALESCE(v.answered,0) DESC,",
        "joined" => "",
        _ => return Err(invalid("未知的排序方式")),
    };
    let total=sqlx::query_scalar("SELECT count(*) FROM class_members m JOIN users u ON u.id=m.student_id WHERE m.class_id=$1 AND m.status='approved' AND strpos(lower(u.display_name),lower($2))>0")
        .bind(id).bind(term).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    let items = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {FIELDS} FROM class_members m
       JOIN users u ON u.id=m.student_id LEFT JOIN student_profiles s ON s.user_id=m.student_id
       LEFT JOIN class_recipients r ON r.member_id=m.id AND r.task_id=$1
       LEFT JOIN class_coverage v ON v.work_id=r.work_id
       WHERE m.class_id=$1 AND m.status='approved' AND strpos(lower(u.display_name),lower($2))>0
       ORDER BY {sort} m.joined_at,m.id LIMIT $3 OFFSET $4"
    )))
    .bind(id)
    .bind(term)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .into_iter()
    .map(Row::member)
    .collect();
    Ok(ClassMembers { items, total })
}

#[derive(FromRow)]
pub(super) struct Task {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub question_type: String,
    pub question_types:
        Option<sqlx::types::Json<Vec<crate::learning_tasks::plans::dto::PracticeQuestionType>>>,
    pub daily_count: Option<i32>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub revision: i64,
    pub scope_revision: i64,
}
impl Task {
    pub fn scheduled(&self, day: NaiveDate) -> bool {
        self.start_date.is_some_and(|d| d > day)
    }
    pub fn expired(&self, day: NaiveDate) -> bool {
        self.end_date.is_some_and(|d| d < day)
    }
    pub fn quota(&self, total: i64, answered: i64, today: i64) -> i64 {
        self.daily_count
            .map_or(0, |n| i64::from(n).min(total - answered + today))
    }
}
fn ratio(x: i64, n: i64) -> Option<f64> {
    (n > 0).then(|| 100.0 * x as f64 / n as f64)
}
fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}
fn median(values: &mut [f64]) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    (!values.is_empty()).then(|| (values[(values.len() - 1) / 2] + values[values.len() / 2]) / 2.0)
}
fn metrics(
    task: Task,
    day: NaiveDate,
    rows: &[Row],
    classes: Vec<ClassTarget>,
    item_count: i64,
    wordlist_count: i64,
    blocked: bool,
) -> ClassTask {
    let scheduled = task.scheduled(day);
    let expired = task.expired(day);
    let mut progress = Vec::new();
    let mut daily = Vec::new();
    let (mut correct, mut graded, mut completed, mut started) = (0, 0, 0, 0);
    for r in rows {
        if let Some(value) = ratio(r.answered, r.total) {
            progress.push(value);
            if r.answered == r.total {
                completed += 1
            } else if r.answered > 0 {
                started += 1
            }
            correct += r.correct;
            graded += r.graded;
            if !scheduled
                && !expired
                && let Some(p) = ratio(
                    r.today_answered,
                    task.quota(r.total, r.answered, r.today_answered),
                )
            {
                daily.push(p);
            }
        }
    }
    let participating = progress.len() as i64;
    let status = if wordlist_count == 0 {
        "paused"
    } else if participating == 0 {
        "empty"
    } else if completed == participating {
        "completed"
    } else if expired {
        "expired"
    } else if scheduled {
        "scheduled"
    } else {
        "ready"
    };
    ClassTask {
        id: task.id,
        name: task.name,
        kind: task.kind,
        question_type: task.question_type,
        question_types: task.question_types.map(|value| value.0),
        classes,
        item_count,
        wordlist_count,
        daily_count: task.daily_count.map(i64::from),
        start_date: task.start_date,
        end_date: task.end_date,
        status: status.into(),
        average: mean(&progress),
        median: median(&mut progress),
        today: mean(&daily),
        accuracy: ratio(correct, graded),
        participating,
        completed,
        started,
        excluded: rows.len() as i64 - participating,
        blocked,
    }
}
async fn task_rows(tx: &mut Tx<'_>, task: Uuid, class: Option<Uuid>) -> Result<Vec<Row>> {
    sqlx::query_as::<_,Row>(sqlx::AssertSqlSafe(format!("SELECT DISTINCT ON(r.student_id) {FIELDS}
       FROM class_recipients r JOIN class_members m ON m.id=r.member_id AND m.status='approved'
       JOIN users u ON u.id=m.student_id LEFT JOIN student_profiles s ON s.user_id=m.student_id
       JOIN class_coverage v ON v.work_id=r.work_id WHERE r.task_id=$1 AND ($2::uuid IS NULL OR r.class_id=$2)
       ORDER BY r.student_id,m.joined_at,m.id")))
       .bind(task).bind(class).fetch_all(&mut **tx).await.map_err(AppError::internal)
}
pub(super) async fn summary(
    tx: &mut Tx<'_>,
    id: Uuid,
    class: Option<Uuid>,
) -> Result<(ClassTask, Vec<ClassMember>)> {
    let day = today(tx).await?;
    summary_for_day(tx, id, class, day).await
}

async fn summary_for_day(
    tx: &mut Tx<'_>,
    id: Uuid,
    class: Option<Uuid>,
    day: NaiveDate,
) -> Result<(ClassTask, Vec<ClassMember>)> {
    let task: Task = sqlx::query_as("SELECT * FROM class_tasks WHERE id=$1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(missing)?;
    let classes=sqlx::query_as::<_,ClassTarget>("SELECT c.id,c.name,count(m.id) member_count FROM class_targets t
        JOIN teacher_classes c ON c.id=t.class_id LEFT JOIN class_recipients r ON r.class_id=c.id AND r.task_id=t.task_id
        LEFT JOIN class_members m ON m.id=r.member_id AND m.status='approved'
        WHERE t.task_id=$1 GROUP BY c.id ORDER BY c.name,c.id")
        .bind(id).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    if class.is_some_and(|c| !classes.iter().any(|t| t.id == c)) {
        return Err(missing());
    }
    let rows = task_rows(tx, id, class).await?;
    let scope = class.unwrap_or(id);
    let saved = sqlx::query_scalar::<_, sqlx::types::Json<ClassTask>>(
        "SELECT CASE WHEN (created_at AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date = $4
            THEN summary ELSE summary || '{\"today\":null}'::jsonb END FROM class_task_reports WHERE task_id=$1 AND scope_id=$2 AND revision=$3",
    )
    .bind(id)
    .bind(scope)
    .bind(task.revision)
    .bind(day)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let report = if let Some(saved) = saved {
        saved.0
    } else {
        let (items,lists,blocked):(i64,i64,bool)=sqlx::query_as("SELECT
          (SELECT count(DISTINCT entry_id) FROM class_sources cs CROSS JOIN unnest(cs.platform_entry_ids) AS entry_id WHERE cs.task_id=$1)
            + COALESCE(sum(custom_count),0)::bigint,
          count(*),COALESCE(bool_or(NOT available),false) OR EXISTS(SELECT FROM class_goals g WHERE g.task_id=$1 AND g.entry_id IS NOT NULL
            AND NOT EXISTS (SELECT FROM learning_source.current_publications p WHERE p.entry_id=g.entry_id AND p.teaching_eligible AND p.wordlist_archive_generation=g.archive_generation))
          FROM class_source_access WHERE task_id=$1").bind(id).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
        metrics(task, day, &rows, classes, items, lists, blocked)
    };
    Ok((report, rows.into_iter().map(Row::member).collect()))
}
async fn freeze(tx: &mut Tx<'_>, id: Uuid, class: Option<Uuid>, force: bool) -> Result<()> {
    let report = summary(tx, id, class).await?.0;
    if force || matches!(report.status.as_str(), "completed" | "expired") {
        sqlx::query(
            "INSERT INTO class_task_reports(task_id,scope_id,revision,summary)
            SELECT id,$2,revision,$3 FROM class_tasks WHERE id=$1 ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(class.unwrap_or(id))
        .bind(sqlx::types::Json(report))
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    Ok(())
}
pub(super) async fn archive_fixed(tx: &mut Tx<'_>, id: Uuid) -> Result<()> {
    if sqlx::query("SELECT id FROM class_tasks WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .is_some()
    {
        freeze(tx, id, None, true).await?;
    }
    Ok(())
}

pub(super) async fn before_membership_change(
    tx: &mut Tx<'_>,
    class: Uuid,
    member: Uuid,
) -> Result<()> {
    archive_fixed(tx, class).await?;
    sqlx::query("UPDATE class_tasks SET revision=revision+1 WHERE id=$1")
        .bind(class)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let assignments: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM class_tasks t JOIN class_recipients r ON r.task_id=t.id
        WHERE r.member_id=$1 AND t.kind<>'fixed' ORDER BY t.id FOR UPDATE OF t",
    )
    .bind(member)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    for id in assignments {
        freeze(tx, id, Some(class), false).await?;
        freeze(tx, id, None, false).await?;
    }
    Ok(())
}
pub(super) async fn finish(tx: &mut Tx<'_>, task: Uuid, work: Uuid) -> Result<()> {
    let classes: Vec<Uuid> =
        sqlx::query_scalar("SELECT class_id FROM class_recipients WHERE work_id=$1")
            .bind(work)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    for class in classes {
        freeze(tx, task, Some(class), false).await?
    }
    freeze(tx, task, None, false).await
}

pub(super) async fn tasks(state: &AppState, owner: Uuid, query: TaskQuery) -> Result<ClassTasks> {
    let mut tx = if query.history.is_some() {
        let mut tx = task_list_snapshot(&state.pool).await?;
        // This request only reads; row locks in a repeatable-read transaction
        // can fail if a class is edited after our snapshot has started.
        let (verified, class_owned): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS(SELECT FROM teacher_profiles WHERE user_id=$1 AND verified),
                   ($2::uuid IS NULL OR EXISTS(SELECT FROM teacher_classes WHERE id=$2 AND teacher_id=$1))",
        )
        .bind(owner)
        .bind(query.class_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if !verified {
            return Err(AppError::forbidden(
                ErrorCode::Forbidden,
                "需要通过教师认证",
            ));
        }
        if !class_owned {
            return Err(missing());
        }
        tx
    } else {
        let mut tx = teacher(state, owner).await?;
        if let Some(class) = query.class_id {
            owned(&mut tx, owner, class, false).await?;
        }
        tx
    };
    let search = ClassSearch {
        q: query.q,
        page: query.page,
        page_size: query.page_size,
    };
    let (q, limit, offset) = search.params()?;
    let day = today(&mut tx).await?;
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT t.id FROM class_tasks t
        WHERE t.teacher_id=$1 AND strpos(lower(t.name),lower($2))>0
         AND ($3::uuid IS NULL OR EXISTS(SELECT FROM class_targets x WHERE x.task_id=t.id AND x.class_id=$3))
         AND EXISTS(SELECT FROM class_sources s WHERE s.task_id=t.id)
         AND ($5::boolean IS NULL OR $5=COALESCE(
             (SELECT (h.summary->>'status') IN ('completed','expired') FROM class_task_reports h
                WHERE h.task_id=t.id AND h.scope_id=COALESCE($3,t.id) AND h.revision=t.revision),
             (SELECT count(*)>0 AND (COALESCE(t.end_date<$4,false) OR bool_and(v.answered=v.total))
                FROM class_recipients r JOIN class_members m ON m.id=r.member_id AND m.status='approved'
                JOIN class_coverage v ON v.work_id=r.work_id
                WHERE r.task_id=t.id AND ($3 IS NULL OR r.class_id=$3) AND v.total>0)))
        ORDER BY t.kind='fixed' DESC, (COALESCE(t.end_date<$4,false) OR EXISTS(SELECT FROM class_task_reports h WHERE h.task_id=t.id
            AND h.scope_id=COALESCE($3,t.id) AND h.revision=t.revision)) ASC NULLS FIRST,t.created_at DESC,t.id DESC")
        .bind(owner).bind(q).bind(query.class_id).bind(day).bind(query.history).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    let total = ids.len() as i64;
    let mut items = Vec::new();
    for id in ids.into_iter().skip(offset as usize).take(limit as usize) {
        items.push(summary_for_day(&mut tx, id, query.class_id, day).await?.0);
    }
    Ok(ClassTasks { items, total })
}
pub(super) async fn task(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    q: ClassFilter,
) -> Result<ClassTaskDetail> {
    let mut tx = teacher(state, owner).await?;
    sqlx::query("SELECT id FROM class_tasks WHERE id=$1 AND teacher_id=$2 FOR SHARE")
        .bind(id)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(missing)?;
    let (task, members) = summary(&mut tx, id, q.class_id).await?;
    let sources = sources::read(&mut tx, id).await?;
    Ok(ClassTaskDetail {
        task,
        members,
        sources,
    })
}

async fn units(
    tx: &mut Tx<'_>,
    task: Uuid,
    work: Option<Uuid>,
    source: ClassSource,
) -> Result<ClassStudyList> {
    let mut progress = ClassProgress::default();
    let mut units = Vec::new();
    if source.available {
        #[derive(FromRow)]
        struct Unit {
            word: String,
            definition: String,
            question_type: String,
            answered: i64,
            correct: i64,
            graded: i64,
            total: i64,
        }
        let rows: Vec<Unit> = sqlx::query_as(
            "WITH evidence AS (SELECT g.unit_key,g.position,g.profile,g.exercise,w.id AS recipient,a.correct,a.graded,a.question_type
               FROM class_goals g LEFT JOIN class_works w ON w.task_id=g.task_id AND w.profile=g.profile
                 AND ($2::uuid IS NULL OR w.id=$2) AND EXISTS(SELECT FROM class_recipients r JOIN class_members m ON m.id=r.member_id WHERE r.work_id=w.id AND m.status='approved')
               LEFT JOIN class_answers a ON a.work_id=w.id AND a.goal_id=g.id
               WHERE g.task_id=$1 AND $3=ANY(g.sources) AND ($2 IS NULL OR w.id=$2)
                 AND (g.entry_id IS NULL OR EXISTS (SELECT FROM learning_source.current_publications p
                  WHERE p.entry_id=g.entry_id AND p.teaching_eligible AND p.wordlist_archive_generation=g.archive_generation)))
             SELECT COALESCE((array_agg(COALESCE(exercise#>>'{answer,translation,target_word}',exercise#>>'{answer,follow_along,snapshot,word}',exercise#>>'{answer,answers,0}') ORDER BY recipient IS NULL,profile))[1],'') AS word,
               COALESCE((array_agg(exercise#>>'{prompt,definition}' ORDER BY recipient IS NULL,profile))[1],'') AS definition,
               CASE
                 WHEN bool_or(COALESCE(question_type='translation',exercise->'answer' ? 'translation')) THEN 'translation'
                 WHEN bool_or(COALESCE(question_type='follow_along',exercise->'answer' ? 'follow_along')) THEN 'follow_along'
                 WHEN bool_or(COALESCE(question_type='multi_select',exercise->'answer' ? 'multi_select')) THEN 'multi_select'
                 WHEN bool_or(COALESCE(question_type='choice',exercise->'answer' ? 'choice')) THEN 'choice'
                 ELSE 'spelling' END AS question_type,
               count(correct) AS answered,count(*) FILTER(WHERE correct) AS correct,
               count(*) FILTER(WHERE graded) AS graded,count(recipient) AS total
             FROM evidence GROUP BY unit_key ORDER BY min(position)")
            .bind(task).bind(work).bind(source.id).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        for unit in rows {
            progress.total += unit.total;
            progress.covered += unit.answered;
            progress.answered += unit.answered;
            progress.correct += unit.correct;
            progress.graded += unit.graded;
            units.push(ClassUnit {
                word: unit.word,
                definition: unit.definition,
                question_type: unit.question_type,
                answered: unit.answered,
                correct: unit.correct,
                graded: (unit.graded != unit.answered).then_some(unit.graded),
            });
        }
    }
    Ok(ClassStudyList {
        source,
        progress,
        units,
    })
}
pub(super) async fn study(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    member: Uuid,
    q: StudyQuery,
) -> Result<ClassStudy> {
    let mut tx = teacher(state, owner).await?;
    owned(&mut tx, owner, id, false).await?;
    let task = q.task_id.unwrap_or(id);
    let row=sqlx::query_as::<_,Row>(sqlx::AssertSqlSafe(format!("SELECT {FIELDS} FROM class_members m JOIN users u ON u.id=m.student_id
       LEFT JOIN student_profiles s ON s.user_id=m.student_id LEFT JOIN class_recipients r ON r.member_id=m.id AND r.task_id=$3
       LEFT JOIN class_coverage v ON v.work_id=r.work_id WHERE m.class_id=$1 AND m.id=$2 AND m.status='approved'
       AND ($1=$3 OR r.work_id IS NOT NULL)")))
       .bind(id).bind(member).bind(task).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(missing)?;
    let work: Option<Uuid> = sqlx::query_scalar(
        "SELECT work_id FROM class_recipients WHERE task_id=$1 AND member_id=$2",
    )
    .bind(task)
    .bind(member)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let mut wordlists = Vec::new();
    if let Some(work) = work {
        for s in sources::read(&mut tx, task).await? {
            wordlists.push(units(&mut tx, task, Some(work), s).await?)
        }
    }
    Ok(ClassStudy {
        member: row.member(),
        wordlists,
    })
}
pub(super) async fn source(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    list: Uuid,
) -> Result<ClassStudyList> {
    let mut tx = teacher(state, owner).await?;
    owned(&mut tx, owner, id, false).await?;
    let s = sources::read(&mut tx, id)
        .await?
        .into_iter()
        .find(|s| s.id == list)
        .ok_or_else(missing)?;
    units(&mut tx, id, None, s).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn averages_use_unrounded_percentages_and_include_unstarted() {
        let mut values = [100., 0., 50., 10.];
        assert_eq!(mean(&values), Some(40.));
        assert_eq!(median(&mut values), Some(30.));
        assert_eq!(ratio(0, 0), None);
        assert_eq!(ratio(0, 5), Some(0.));
    }

    #[test]
    fn task_metrics_preserve_date_boundaries_and_status_precedence() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 17).unwrap();
        let yesterday = day.pred_opt();
        let tomorrow = day.succ_opt();
        for (start_date, end_date, answered, wordlist_count, status, today) in [
            (Some(day), Some(day), 1, 1, "ready", Some(50.)),
            (None, None, 1, 1, "ready", Some(50.)),
            (tomorrow, None, 1, 1, "scheduled", None),
            (None, yesterday, 1, 1, "expired", None),
            (None, yesterday, 4, 1, "completed", None),
            (None, yesterday, 4, 0, "paused", None),
        ] {
            let task = Task {
                id: Uuid::nil(),
                name: "任务".into(),
                kind: "daily".into(),
                question_type: "choice".into(),
                question_types: None,
                daily_count: Some(2),
                start_date,
                end_date,
                revision: 1,
                scope_revision: 1,
            };
            let row = Row {
                id: Uuid::nil(),
                class_id: Uuid::nil(),
                student_name: String::new(),
                avatar_url: String::new(),
                joined_at: DateTime::UNIX_EPOCH,
                cefr_level: None,
                english_variant: None,
                total: 4,
                answered,
                correct: answered,
                graded: answered,
                today_answered: 1,
            };
            let report = metrics(task, day, &[row], Vec::new(), 4, wordlist_count, false);
            assert_eq!(report.status, status);
            assert_eq!(report.today, today, "{status}");
        }
    }
}
