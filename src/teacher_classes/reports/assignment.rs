//! Evidence is keyed by the original work. A learner shared by multiple classes
//! has one set of first answers. Remediation never contributes to this query.
use super::*;
use crate::teacher_classes::publish;
use std::collections::BTreeMap;

#[derive(FromRow)]
struct Evidence {
    work_id: Uuid,
    profile: String,
    invalid_count: i64,
    reachable: i64,
    #[sqlx(json)]
    by_type: Vec<ClassTypeReport>,
}

const EVIDENCE:&str = "WITH targets AS (
    SELECT w.id work_id,g.id goal_id,g.exercise->'answer' AS snapshot,
           a.id IS NOT NULL answered,a.correct,a.graded,a.skipped
    FROM class_works w JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
    LEFT JOIN class_answers a ON a.work_id=w.id AND a.goal_id=g.id
    WHERE w.id=ANY($1)
), kinds AS (
    SELECT work_id,CASE
        WHEN snapshot ? 'dictation' THEN 'dictation'
        WHEN snapshot ? 'translation' THEN 'translation'
        WHEN snapshot ? 'follow_along' THEN 'follow_along'
        WHEN snapshot ? 'multi_select' THEN 'multi_select'
        WHEN snapshot ? 'choice' OR jsonb_array_length(snapshot->'custom_options')>0 THEN 'single_choice'
        ELSE 'spelling' END AS question_type,
      count(*) total,count(*) FILTER(WHERE answered) answered,count(*) FILTER(WHERE correct) correct,
      count(*) FILTER(WHERE graded) graded,count(*) FILTER(WHERE NOT graded AND NOT skipped) ungraded,
      count(*) FILTER(WHERE skipped) skipped
    FROM targets GROUP BY 1,2
), reports AS (
    SELECT work_id,jsonb_agg(to_jsonb(k)-'work_id' ORDER BY question_type) by_type
    FROM kinds k GROUP BY work_id
)
SELECT r.*,w.profile,
    CASE WHEN t.ended_at IS NOT NULL THEN COALESCE(
       (SELECT (f.summary->>'invalid_count')::bigint FROM class_task_reports f
          WHERE f.task_id=t.id AND f.scope_id=w.id AND f.revision=t.revision),0)
       ELSE (SELECT count(*) FROM class_invalid_goals i WHERE i.work_id=r.work_id)
    END invalid_count,
    (SELECT count(*) FROM class_available_goals g WHERE g.work_id=r.work_id
       AND NOT EXISTS(SELECT FROM class_answers a WHERE a.work_id=g.work_id AND a.goal_id=g.goal_id)) reachable
FROM reports r JOIN class_works w ON w.id=r.work_id JOIN class_tasks t ON t.id=w.task_id";

pub(super) async fn members(
    tx: &mut Tx<'_>,
    task: &Task,
    day: NaiveDate,
    rows: &mut [Row],
) -> Result<()> {
    let works: Vec<_> = rows.iter().filter_map(|r| r.work_id).collect();
    let mut evidence: BTreeMap<_, _> = sqlx::query_as::<_, Evidence>(EVIDENCE)
        .bind(&works)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .map(|e| (e.work_id, e))
        .collect();
    for row in rows {
        let Some(e) = row.work_id.and_then(|id| evidence.remove(&id)) else {
            continue;
        };
        // The membership screen follows current settings. A published paper
        // must continue to identify the exact cohort that received it.
        if let Some((level, variant)) = e.profile.split_once('/') {
            row.cefr_level = Some(level.to_owned());
            row.english_variant = Some(variant.to_owned());
        }
        let today_total = task.quota(row.total, row.answered, row.today_answered);
        let status = if row.answered == row.total {
            "completed"
        } else if row.answered + e.invalid_count == row.total {
            "partial"
        } else if task.ended_at.is_some() {
            "ended"
        } else if task.expired(day) {
            "expired"
        } else if task.scheduled(day) {
            "scheduled"
        } else if today_total > 0 && row.today_answered >= today_total {
            "today_completed"
        } else if e.reachable == 0 {
            "paused"
        } else {
            "ready"
        };
        row.report = Some(MemberAssignmentReport {
            status: status.into(),
            invalid_count: e.invalid_count,
            today_answered: row.today_answered,
            today_total,
            shortfall: task.shortfall(day, row.total, row.answered, row.today_answered),
            by_type: e.by_type,
        });
    }
    Ok(())
}

pub(super) async fn aggregate(
    tx: &mut Tx<'_>,
    task: &Task,
    day: NaiveDate,
    class: Option<Uuid>,
    rows: &[Row],
    exclusions: BTreeMap<String, i64>,
) -> Result<AssignmentReport> {
    let mut by_type = BTreeMap::<String, ClassTypeReport>::new();
    let (mut unstarted, mut partial, mut shortfall, mut blocked_count) = (0, 0, 0, 0);
    for row in rows {
        let Some(member) = &row.report else { continue };
        partial += i64::from(member.status == "partial");
        blocked_count += i64::from(member.status == "paused" || member.invalid_count > 0);
        unstarted += i64::from(row.answered == 0 && member.status != "partial");
        shortfall += member.shortfall;
        for item in &member.by_type {
            let total = by_type
                .entry(item.question_type.clone())
                .or_insert_with(|| ClassTypeReport {
                    question_type: item.question_type.clone(),
                    ..Default::default()
                });
            total.answered += item.answered;
            total.total += item.total;
            total.graded += item.graded;
            total.correct += item.correct;
            total.skipped += item.skipped;
            total.ungraded += item.ungraded;
        }
    }
    let (published,end_affected,end_unfinished):(i64,i64,i64)=sqlx::query_as(
        "WITH scope AS (
            SELECT w.id,w.completed_day,
              EXISTS(SELECT FROM class_recipients r WHERE r.work_id=w.id AND ($2::uuid IS NULL OR r.class_id=$2)) published,
              w.closed_progress IS NULL AND EXISTS(
                SELECT FROM class_recipients r JOIN class_members m ON m.id=r.member_id
                WHERE r.work_id=w.id AND m.status='approved') active
            FROM class_works w WHERE w.task_id=$1
        )
        SELECT count(*) FILTER(WHERE published),count(*) FILTER(WHERE active),
           count(*) FILTER(WHERE active AND completed_day IS NULL AND NOT EXISTS(
             SELECT FROM class_partial_works p WHERE p.work_id=scope.id))
        FROM scope")
        .bind(task.id).bind(class).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    let can_end = task.ended_at.is_none()
        && !task.expired(day)
        && (end_unfinished > 0 || has_remediation(tx, task, day).await?);
    Ok(AssignmentReport {
        revision: task.end_revision,
        published: if class.is_none() {
            task.assigned_count.unwrap_or(published)
        } else {
            published
        },
        active: rows.len() as i64,
        unstarted,
        partial,
        shortfall,
        blocked_count,
        exclusions,
        by_type: by_type.into_values().collect(),
        can_end,
        end_affected,
        end_unfinished,
        ended_at: task.ended_at,
    })
}

async fn has_remediation(tx: &mut Tx<'_>, task: &Task, day: NaiveDate) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT FROM class_works w
            WHERE w.task_id=$1 AND w.closed_progress IS NULL AND w.completed_day IS NOT NULL
              AND ($2 OR w.completed_day+7 >= $3)
              AND EXISTS (
                SELECT FROM class_available_goals g WHERE g.work_id=w.id AND (
                    EXISTS(SELECT FROM class_remedy_targets e WHERE e.work_id=w.id AND e.goal_id=g.goal_id)
                    OR EXISTS(SELECT FROM class_remedies r JOIN class_answers a ON a.id=r.answer_id
                        WHERE r.work_id=w.id AND r.answered_at IS NULL AND a.goal_id=g.goal_id))))")
        .bind(task.id).bind(task.kind=="daily").bind(day)
        .fetch_one(&mut **tx).await.map_err(AppError::internal)
}

pub(super) fn project(task: &mut ClassTask, report: AssignmentReport, rows: &[Row]) {
    if let Some(frozen) = &mut task.report {
        frozen.active = report.active;
        frozen.revision = report.revision;
        frozen.can_end = report.can_end;
        frozen.end_affected = report.end_affected;
        frozen.end_unfinished = report.end_unfinished;
        frozen.ended_at = report.ended_at;
    } else {
        // Partial settlements are terminal. Do not also show them as in progress.
        task.started = task.participating - task.completed - report.partial - report.unstarted;
        if report.partial > 0 && report.partial + task.completed == task.participating {
            task.status = "partial".into();
        } else if report.active == 0 {
            task.status = "expired".into();
        } else if task.status == "ready"
            && rows.iter().all(|r| {
                r.report.as_ref().is_some_and(|m| {
                    matches!(m.status.as_str(), "paused" | "partial" | "completed")
                })
            })
        {
            task.status = "paused".into();
        }
        task.blocked = report.blocked_count > 0;
        task.report = Some(report);
    }
    if task.report.as_ref().is_some_and(|r| r.ended_at.is_some()) {
        task.status = "ended".into();
        task.blocked = false;
    }
}

pub(in crate::teacher_classes) async fn end(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    input: EndClassTask,
    v2: bool,
) -> Result<ClassTask> {
    let mut tx = teacher(state, owner).await?;
    let hash = crate::platform::hash_json(&("end", id, &input))?;
    let replay = publish::receipt(&mut tx, owner, input.idempotency_key, &hash).await?;
    let task: Task =
        sqlx::query_as("SELECT * FROM class_tasks WHERE id=$1 AND teacher_id=$2 FOR UPDATE")
            .bind(id)
            .bind(owner)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(missing)?;
    if !v2 {
        return Err(changed());
    }
    if task.assignment_version != 2 || task.kind == "fixed" {
        return Err(invalid("仅支持结束新版每日或长期作业"));
    }
    if task.ended_at.is_none() {
        if task.end_revision != input.expected_revision {
            return Err(changed());
        }
        let summary = summary(&mut tx, id, None).await?.0;
        if !summary.report.as_ref().is_some_and(|r| r.can_end) {
            return Err(changed());
        }
        // Keep the per-class summaries at the point of closure. After closure
        // member rows are still read against current membership permissions.
        for target in &summary.classes {
            freeze(&mut tx, id, Some(target.id), true).await?;
        }
        save_report(&mut tx, id, None, &summary).await?;
        // Once ended, live grants no longer distinguish loss of material from
        // closure itself. Snapshot only the affected work scopes (UUID v4,
        // distinct from task and class UUID v7). No content or roster is kept.
        sqlx::query(
            "INSERT INTO class_task_reports(task_id,scope_id,revision,summary)
             SELECT $1,w.id,$2,jsonb_build_object('invalid_count',count(*))
             FROM class_works w JOIN class_invalid_goals i ON i.work_id=w.id
             WHERE w.task_id=$1 GROUP BY w.id",
        )
        .bind(id)
        .bind(task.revision)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        sqlx::query(
            "UPDATE class_tasks SET ended_at=clock_timestamp(),ended_by=$2,
            end_reason='teacher',end_revision=end_revision+1 WHERE id=$1",
        )
        .bind(id)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if task.kind == "daily" {
            sqlx::query(
                "SELECT check_in_class(id,check_in_day(statement_timestamp())) FROM class_works
                    WHERE task_id=$1 ORDER BY id",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        }
    }
    if replay.is_none() {
        publish::record(&mut tx, owner, input.idempotency_key, hash, id).await?;
    }
    let result = summary(&mut tx, id, None).await?.0;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}
