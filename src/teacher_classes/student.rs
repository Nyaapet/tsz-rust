//! Read the membership, teacher, grants and personal progress in one snapshot.
//! No student detail endpoint starts a question or creates a work record.
use super::{common::*, model::*, practice, reports::Task};
use crate::{
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    learning_tasks::repository,
    state::AppState,
};
use chrono::{DateTime, Utc};
use std::{cmp::Ordering, collections::HashMap};
use uuid::Uuid;

async fn snapshot<'a>(state: &'a AppState, auth: &AuthUser) -> Result<Tx<'a>> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    repository::learner(&mut tx, auth).await?;
    Ok(tx)
}

async fn joined(
    tx: &mut Tx<'_>,
    user: Uuid,
    class: Option<Uuid>,
    v2: bool,
) -> Result<Vec<StudentClass>> {
    sqlx::query_as(
        "WITH roster AS (
            SELECT m.id membership_id,m.joined_at,c.id,c.name,c.code,c.campus_name,
                   c.member_count,c.wordlist_count,u.display_name,
                   (SELECT count(*) FROM class_member_tasks a WHERE a.member_id=m.id
                     AND ($3 OR a.assignment_version=1)) task_count,
                   (p.verified IS TRUE AND u.status='active' AND NOT EXISTS (
                       SELECT FROM account_deletion_requests d WHERE d.user_id=u.id
                       AND d.status='pending' AND d.effective_at<=clock_timestamp())) active
            FROM class_members m JOIN teacher_class_counts c ON c.id=m.class_id
            JOIN users u ON u.id=c.teacher_id LEFT JOIN teacher_profiles p ON p.user_id=u.id
            WHERE m.student_id=$1 AND m.status='approved' AND ($2::uuid IS NULL OR c.id=$2)
        )
        SELECT membership_id,joined_at,id,name,active,
            CASE WHEN active THEN code END code,
            CASE WHEN active THEN campus_name END campus_name,
            CASE WHEN active THEN display_name ELSE '' END teacher_name,
            CASE WHEN active THEN member_count ELSE 0 END member_count,
            CASE WHEN active THEN wordlist_count ELSE 0 END wordlist_count,
            CASE WHEN active THEN task_count ELSE 0 END task_count
        FROM roster ORDER BY joined_at DESC,id",
    )
    .bind(user)
    .bind(class)
    .bind(v2)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}

pub(super) async fn joined_classes(
    state: &AppState,
    auth: &AuthUser,
    v2: bool,
) -> Result<StudentClasses> {
    let mut tx = snapshot(state, auth).await?;
    let items = joined(&mut tx, auth.subject, None, v2).await?;
    Ok(StudentClasses {
        total: items.len() as i64,
        items,
    })
}

pub(super) async fn student_class(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    v2: bool,
) -> Result<StudentClass> {
    let mut tx = snapshot(state, auth).await?;
    joined(&mut tx, auth.subject, Some(id), v2)
        .await?
        .pop()
        .ok_or_else(missing)
}

pub(super) async fn active<'a>(
    state: &'a AppState,
    auth: &AuthUser,
    id: Uuid,
) -> Result<(Tx<'a>, StudentClass)> {
    let mut tx = snapshot(state, auth).await?;
    let class = joined(&mut tx, auth.subject, Some(id), false)
        .await?
        .pop()
        .filter(|c| c.active)
        .ok_or_else(missing)?;
    Ok((tx, class))
}

#[derive(sqlx::FromRow)]
struct Assignment {
    #[sqlx(flatten)]
    task: Task,
    created_at: DateTime<Utc>,
    work_id: Option<Uuid>,
}

async fn assignments(
    tx: &mut Tx<'_>,
    user: Uuid,
    class: &StudentClass,
    task: Option<Uuid>,
    q: &str,
    v2: bool,
) -> Result<Vec<StudentClassTask>> {
    // Check membership before negotiating the version, including on a direct link.
    let rows: Vec<Assignment> = sqlx::query_as(
        "SELECT t.*,a.work_id FROM class_member_tasks a
         JOIN class_tasks t ON t.id=a.task_id
         WHERE a.class_id=$1 AND a.member_id=$2 AND ($3::uuid IS NULL OR t.id=$3)
           AND strpos(lower(t.name),lower($4))>0
           AND ($5 OR a.assignment_version=1 OR $3 IS NOT NULL)",
    )
    .bind(class.id)
    .bind(class.membership_id)
    .bind(task)
    .bind(q)
    .bind(v2)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if !v2 && rows.iter().any(|r| r.task.assignment_version == 2) {
        return Err(upgrade());
    }
    let ids: Vec<_> = rows.iter().filter_map(|r| r.work_id).collect();
    let mut works = HashMap::new();
    if !ids.is_empty() {
        let scope = practice::WorkScope::Class {
            member: class.membership_id,
            ids: &ids,
        };
        for w in practice::load(tx, user, scope, "", ids.len() as i64, 0).await? {
            works.insert(w.id, w);
        }
    }
    Ok(rows
        .into_iter()
        .map(|row| {
            let t = row.task;
            let work = row.work_id.and_then(|id| works.remove(&id));
            StudentClassTask {
                id: t.id,
                name: t.name,
                kind: t.kind,
                created_at: row.created_at,
                start_date: t.start_date,
                end_date: t.end_date,
                daily_count: work.as_ref().and(t.daily_count).map(i64::from),
                work,
            }
        })
        .collect())
}

fn task_order(a: &StudentClassTask, b: &StudentClassTask) -> Ordering {
    fn priority(task: &StudentClassTask) -> u8 {
        match task.work.as_ref().map(|w| w.status.as_str()) {
            Some("ready") => 0,
            Some("today_completed") => 1,
            Some("scheduled") => 2,
            Some("paused" | "empty") => 3,
            Some("completed") => 4,
            Some("expired" | "ended" | "partial") => 5,
            _ => 6,
        }
    }
    fn progress(task: &StudentClassTask) -> Option<(i128, i128)> {
        let w = task.work.as_ref()?;
        let (done, total) = if task.kind == "daily"
            && w.today_total > 0
            && !matches!(
                w.status.as_str(),
                "scheduled" | "completed" | "expired" | "ended" | "partial"
            ) {
            (w.today_answered, w.today_total)
        } else {
            (w.progress.covered, w.progress.total)
        };
        (total > 0).then_some((done.into(), total.into()))
    }
    priority(a)
        .cmp(&priority(b))
        .then_with(|| match (progress(a), progress(b)) {
            (Some((x, n)), Some((y, m))) => (y * n).cmp(&(x * m)),
            (x, y) => y.cmp(&x),
        })
        .then_with(|| b.created_at.cmp(&a.created_at))
        .then_with(|| a.id.cmp(&b.id))
}

pub(super) async fn student_class_tasks(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    query: ClassSearch,
    v2: bool,
) -> Result<StudentClassTasks> {
    let (mut tx, class) = active(state, auth, id).await?;
    let (q, limit, offset) = query.params()?;
    let mut items = assignments(&mut tx, auth.subject, &class, None, q, v2).await?;
    items.sort_unstable_by(task_order);
    Ok(StudentClassTasks {
        total: items.len() as i64,
        items: items
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect(),
    })
}

pub(super) async fn student_class_task(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    task: Uuid,
    v2: bool,
) -> Result<StudentClassTask> {
    let (mut tx, class) = active(state, auth, id).await?;
    assignments(&mut tx, auth.subject, &class, Some(task), "", v2)
        .await?
        .pop()
        .ok_or_else(missing)
}

pub(super) async fn sources(
    tx: &mut Tx<'_>,
    class: &StudentClass,
    list: Option<Uuid>,
    q: &str,
) -> Result<Vec<StudentClassSource>> {
    // Use the authorised snapshot for counts. A withdrawn list is just a slot in
    // the teacher's ordering, including when searching by name.
    sqlx::query_as(
        "SELECT s.wordlist_id id,s.available,
            CASE WHEN s.available THEN w.name ELSE '' END name,
            CASE WHEN s.available THEN COALESCE(u.display_name,a.display_name,'') ELSE '' END author_name,
            s.available AND s.public_generation IS NULL is_private,
            CASE WHEN s.available THEN s.item_count ELSE 0 END item_count,
            CASE WHEN s.available THEN s.custom_count ELSE 0 END custom_count,
            CASE WHEN NOT s.available OR s.public_generation IS NULL THEN 'none'
                 WHEN w.owner_user_id=cw.student_id THEN 'own'
                 WHEN w.owner_admin_id IS NOT NULL THEN 'platform' ELSE 'public' END interaction,
            counts.total,counts.covered
         FROM class_recipients r JOIN class_works cw ON cw.id=r.work_id AND cw.closed_progress IS NULL
         JOIN class_tasks t ON t.id=r.task_id AND t.kind='fixed'
         JOIN class_source_access s ON s.task_id=t.id
         LEFT JOIN wordlists w ON w.id=s.wordlist_id
         LEFT JOIN users u ON u.id=w.owner_user_id LEFT JOIN admins a ON a.id=w.owner_admin_id
         CROSS JOIN LATERAL (
             SELECT count(*) total,count(answer.id) covered FROM class_goals g
             LEFT JOIN class_answers answer ON answer.work_id=cw.id AND answer.goal_id=g.id
             WHERE s.available AND g.task_id=t.id AND g.profile=cw.profile AND s.wordlist_id=ANY(g.sources)
         ) counts
         WHERE r.task_id=$1 AND r.class_id=$1 AND r.member_id=$2
           AND ($3::uuid IS NULL OR s.wordlist_id=$3)
           AND ($4='' OR (s.available AND strpos(lower(w.name),lower($4))>0))
         ORDER BY s.position,s.wordlist_id")
        .bind(class.id).bind(class.membership_id).bind(list).bind(q)
        .fetch_all(&mut **tx).await.map_err(AppError::internal)
}

pub(super) async fn student_class_sources(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    query: ClassSearch,
) -> Result<StudentClassSources> {
    let (mut tx, class) = active(state, auth, id).await?;
    let (q, limit, offset) = query.params()?;
    let items = sources(&mut tx, &class, None, q).await?;
    Ok(StudentClassSources {
        total: items.len() as i64,
        items: items
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect(),
    })
}

pub(super) async fn student_class_reading(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    list: Uuid,
) -> Result<StudentClassReading> {
    let (mut tx, class) = active(state, auth, id).await?;
    let source = sources(&mut tx, &class, Some(list), "")
        .await?
        .pop()
        .ok_or_else(missing)?;
    let units = if source.available {
        sqlx::query_as(
            "SELECT g.exercise#>>'{answer,answers,0}' word,
                g.exercise#>>'{prompt,definition}' definition,a.id IS NOT NULL covered
             FROM class_recipients r JOIN class_available_goals live ON live.work_id=r.work_id
             JOIN class_goals g ON g.id=live.goal_id
             LEFT JOIN class_answers a ON a.work_id=r.work_id AND a.goal_id=g.id
             WHERE r.task_id=$1 AND r.class_id=$1 AND r.member_id=$2 AND $3=ANY(g.sources)
             ORDER BY g.position,g.id",
        )
        .bind(id)
        .bind(class.membership_id)
        .bind(list)
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::internal)?
    } else {
        vec![]
    };
    Ok(StudentClassReading { source, units })
}

pub(super) async fn student_class_members(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    query: MemberQuery,
) -> Result<StudentClassMembers> {
    let (mut tx, class) = active(state, auth, id).await?;
    let search = ClassSearch {
        q: query.q,
        page: query.page,
        page_size: query.page_size,
    };
    let (q, limit, offset) = search.params()?;
    let accuracy = match query.sort.as_deref().unwrap_or("progress") {
        "progress" => false,
        "accuracy" => true,
        _ => {
            return Err(AppError::unprocessable(
                ErrorCode::InvalidQuery,
                "未知的排序方式",
            ));
        }
    };
    // Rank on the unrounded ratio. Filtering applies only to the page and its
    // total, never to ties, rank or the learner's unfiltered position.
    sqlx::query_as(
        "WITH roster AS (
            SELECT m.id,m.joined_at,m.id=$2 is_me,u.display_name student_name,
                COALESCE(u.avatar_url,'') avatar_url,s.cefr_level,s.english_variant,
                v.answered::numeric/nullif(v.total,0) progress,
                v.correct::numeric/nullif(v.graded,0) accuracy
            FROM class_members m JOIN users u ON u.id=m.student_id
            LEFT JOIN student_profiles s ON s.user_id=m.student_id
            LEFT JOIN class_recipients r ON r.member_id=m.id AND r.task_id=$1 AND $7
            LEFT JOIN class_coverage v ON v.work_id=r.work_id
            WHERE m.class_id=$1 AND m.status='approved'
         ), scores AS (
            SELECT *,CASE WHEN $3 THEN accuracy ELSE progress END score FROM roster
         ), ranked AS (
            SELECT *,CASE WHEN score IS NOT NULL THEN rank() OVER (ORDER BY score DESC NULLS LAST) END rank,
                score IS NOT NULL AND count(*) OVER (PARTITION BY score)>1 tied,
                row_number() OVER (ORDER BY score DESC NULLS LAST,joined_at,id) pos
            FROM scores
         ), filtered AS (
            SELECT * FROM ranked WHERE strpos(lower(student_name),lower($4))>0
         ), page AS (
            SELECT id,student_name,avatar_url,cefr_level,english_variant,
                round(progress*100)::bigint progress,round(accuracy*100)::bigint accuracy,rank,is_me,pos
            FROM filtered ORDER BY pos LIMIT $5 OFFSET $6
         )
         SELECT COALESCE((SELECT jsonb_agg(to_jsonb(page)-'pos' ORDER BY pos) FROM page),'[]'::jsonb) items,
             (SELECT count(*) FROM filtered) total,rank my_rank,tied my_tied,
             1+(pos-1)/$5 my_page,$7 has_task FROM ranked WHERE is_me")
        .bind(id).bind(class.membership_id).bind(accuracy).bind(q).bind(limit).bind(offset)
        .bind(class.wordlist_count>0)
        .fetch_one(&mut *tx).await.map_err(AppError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daily(status: &str, answered: i64, today: i64, quota: i64) -> StudentClassTask {
        StudentClassTask {
            id: Uuid::now_v7(),
            name: String::new(),
            kind: "daily".into(),
            created_at: Utc::now(),
            start_date: None,
            end_date: None,
            daily_count: Some(5),
            work: Some(ClassWork {
                assignment_version: None,
                invalid_count: None,
                shortfall: None,
                batch_answered: None,
                batch_total: None,
                remedy_days_left: None,
                can_remedy: None,
                id: Uuid::now_v7(),
                name: String::new(),
                kind: "daily".into(),
                status: status.into(),
                added: 0,
                removed: 0,
                revision: 1,
                class_names: vec![],
                wordlists: vec![],
                blocked: false,
                progress: ClassProgress {
                    covered: answered,
                    total: 10,
                    ..Default::default()
                },
                today_answered: today,
                today_total: quota,
                end_date: None,
            }),
        }
    }

    #[test]
    fn daily_sort_uses_the_progress_displayed_on_the_card() {
        let more_today = daily("ready", 3, 2, 5);
        let more_overall = daily("ready", 6, 1, 5);
        assert_eq!(task_order(&more_today, &more_overall), Ordering::Less);
        for status in ["expired", "scheduled", "completed"] {
            let old = daily(status, 8, 0, 2);
            let recent = daily(status, 5, 1, 5);
            assert_eq!(task_order(&old, &recent), Ordering::Less, "{status}");
        }
        assert_eq!(
            task_order(&daily("paused", 8, 0, 0), &daily("paused", 4, 2, 5)),
            Ordering::Less
        );
    }
}
