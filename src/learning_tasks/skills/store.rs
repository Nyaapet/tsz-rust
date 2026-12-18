use super::{
    schedule::{Item, Kind, select_batch},
    *,
};
use crate::learning_tasks::{
    adaptive,
    dto::LearningRunState,
    question::{AnswerSnapshot, business_window},
    repository::{QuestionRow, RunRow, conflict},
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use uuid::Uuid;

pub(crate) async fn register(
    tx: &mut Tx<'_>,
    cycle: Uuid,
    frequencies: &[i32],
) -> Result<(), AppError> {
    sqlx::query("INSERT INTO learning_skill_goals(unit_id,goal_key,word_key,skill,frequency)
 SELECT id,split_part(unit_key,'#',1),COALESCE(entry_id::text,split_part(unit_key,'#',1)),split_part(unit_key,'#',2),($2::integer[])[position+1]
 FROM learning_cycle_units WHERE cycle_id=$1").bind(cycle).bind(frequencies).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}
#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    word_key: String,
    goal_key: String,
    skill: String,
    position: i32,
    practice_next_day: Option<NaiveDate>,
    failed: bool,
    frequency: i32,
    waiting_batches: i64,
    seen: bool,
}
pub(crate) async fn select_units(
    tx: &mut Tx<'_>,
    cycle: Uuid,
    allowed: &[Uuid],
    day: NaiveDate,
    n: usize,
) -> Result<Vec<Uuid>, AppError> {
    Ok(plan_batch(tx, cycle, allowed, day, n).await?.0)
}

async fn plan_batch(
    tx: &mut Tx<'_>,
    cycle: Uuid,
    allowed: &[Uuid],
    day: NaiveDate,
    n: usize,
) -> Result<(Vec<Uuid>, SkillPreview), AppError> {
    let rows:Vec<Row>=sqlx::query_as("WITH scope AS (
 SELECT u.*,g.*,bool_or(covered_answer_id IS NOT NULL) OVER(PARTITION BY word_key) AS seen
 FROM learning_cycle_units u JOIN learning_skill_goals g ON g.unit_id=u.id WHERE cycle_id=$1)
 SELECT * FROM scope WHERE id=ANY($2) AND (covered_answer_id IS NULL OR (practice_next_day<=$3 AND practice_last_day<$3)) ORDER BY position")
 .bind(cycle).bind(allowed).bind(day).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let items: Vec<Item> = rows
        .iter()
        .map(|r| Item {
            word: r.word_key.clone(),
            goal: r.goal_key.clone(),
            kind: if r.skill == "spelling" {
                Kind::Spelling
            } else {
                Kind::Choice
            },
            position: r.position as usize,
            due: r.practice_next_day.map(|d| (d - day).num_days() as i32),
            failed: r.failed,
            frequency: r.frequency as u32,
            wait: r.waiting_batches,
            seen: r.seen,
        })
        .collect();
    let due_first=n!=1||!sqlx::query_scalar::<_,bool>("SELECT COALESCE((SELECT q.practice_kind='review' FROM learning_questions q JOIN learning_runs r ON r.id=q.run_id WHERE r.cycle_id=$1 AND r.state='completed' ORDER BY r.started_at DESC LIMIT 1),false)").bind(cycle).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    let picked = select_batch(&items, n, due_first);
    let preview = super::inventory::summarize(&items, &picked, Default::default());
    Ok((picked.iter().map(|&i| rows[i].id).collect(), preview))
}
pub(crate) async fn freeze_slots(tx: &mut Tx<'_>, run: Uuid, cycle: Uuid) -> Result<(), AppError> {
    sqlx::query("WITH ranked AS (
 SELECT q.id,q.position,g.skill,g.goal_key,g.word_key,q.practice_kind,
 row_number() OVER(PARTITION BY g.word_key ORDER BY q.position)>1 AS exposed,
 (row_number() OVER(ORDER BY q.position)-row_number() OVER(PARTITION BY g.skill ORDER BY q.position)) AS lane
 FROM learning_questions q JOIN learning_skill_goals g ON g.unit_id=q.cycle_unit_id WHERE q.run_id=$1
 ), grouped AS (
 SELECT *, (row_number() OVER(PARTITION BY skill,lane ORDER BY position)-1)/10 AS block FROM ranked
 ), slots AS (
 SELECT *, min(position) OVER(PARTITION BY skill,lane,block) AS first_position, count(*) OVER(PARTITION BY skill,lane,block) AS size FROM grouped
 )
 INSERT INTO learning_skill_slots(question_id,reward_key,group_index,group_size,exposed)
 SELECT id,goal_key,dense_rank() OVER(ORDER BY first_position),size,exposed FROM slots")
 .bind(run).execute(&mut **tx).await.map_err(AppError::internal)?;
    sqlx::query("UPDATE learning_skill_goals g SET waiting_batches=CASE WHEN g.unit_id IN (SELECT cycle_unit_id FROM learning_questions WHERE run_id=$1) THEN 0 ELSE waiting_batches+1 END FROM learning_cycle_units u WHERE g.unit_id=u.id AND u.cycle_id=$2 AND u.covered_answer_id IS NULL").bind(run).bind(cycle).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}
pub(crate) async fn record(
    tx: &mut Tx<'_>,
    q: &QuestionRow,
    id: Uuid,
    correct: bool,
    at: DateTime<Utc>,
) -> Result<(), AppError> {
    let unit = q.cycle_unit_id.ok_or_else(|| conflict("缺少练习目标"))?;
    let day = business_window(at).0;
    let (days,step,due,mut history,seen):(i16,i16,Option<NaiveDate>,Vec<Vec<u8>>,bool)=sqlx::query_as("SELECT practice_success_days,practice_interval_step,practice_next_day,material_history,s.exposed FROM learning_cycle_units u JOIN learning_skill_goals g ON u.id=g.unit_id JOIN learning_skill_slots s ON s.question_id=$2 WHERE u.id=$1 FOR UPDATE OF u,g").bind(unit).bind(q.id).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    let answer: AnswerSnapshot =
        serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
    let early = due.is_some_and(|d| d > day);
    let assisted = seen || q.spelling_hint_seen;
    let mut independent = correct && !assisted && !early;
    let mut exhausted = false;
    if !correct {
        history.clear();
    } else if independent && let Some(key) = adaptive::material(&answer)? {
        if history.contains(&key) {
            exhausted = true;
            independent = false;
        } else if history.len() < 3 {
            history.push(key);
        }
    }
    let mut s = mastery::State {
        days,
        step,
        materials: history.len(),
    };
    s.advance(correct, early, answer.choice.is_some(), independent);
    // A different order of the same four labels is no new evidence. Reconfirming
    // the source can schedule a new check when the dictionary has more material.
    let next = (!exhausted).then(|| day + Duration::days(if independent { s.next() } else { 1 }));
    sqlx::query(
        "INSERT INTO learning_skill_evidence(answer_id,independent,assisted) VALUES ($1,$2,$3)",
    )
    .bind(id)
    .bind(independent)
    .bind(assisted)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    sqlx::query("UPDATE learning_skill_goals SET failed=$2,material_history=$3 WHERE unit_id=$1")
        .bind(unit)
        .bind(!correct)
        .bind(history)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query("UPDATE learning_cycle_units SET practice_success_days=$2,practice_interval_step=$3,practice_last_day=$4,practice_next_day=$5, practice_last_success_day=CASE WHEN $6 THEN $4 WHEN $7 THEN practice_last_success_day END WHERE id=$1")
 .bind(unit).bind(s.days).bind(s.step).bind(day).bind(next).bind(independent).bind(correct).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}

pub(crate) async fn progress(
    tx: &mut Tx<'_>,
    run: &RunRow,
) -> Result<Option<SkillProgress>, AppError> {
    if run.practice_mode.as_deref() != Some(MODE) {
        return Ok(None);
    }
    sqlx::query_as("SELECT $2::bigint AS main_total, count(*) AS main_answered,count(*) FILTER(WHERE e.graded) AS graded_count,
 count(*) FILTER(WHERE a.is_correct AND e.graded) AS first_correct,count(*) FILTER(WHERE e.independent) AS independent_correct,
 count(*) FILTER(WHERE NOT e.graded) AS ungraded_count,
 least(($2::bigint+1)/2,10,count(*) FILTER(WHERE e.graded AND (NOT a.is_correct OR e.assisted))) AS remedy_count,
 greatest(0,least(
    least(($2::bigint+1)/2,10) - (SELECT count(*) FROM learning_skill_remedies WHERE run_id=$1 AND answered_at IS NOT NULL),
    count(*) FILTER(WHERE e.graded AND (NOT a.is_correct OR e.assisted)
        AND NOT EXISTS(SELECT FROM learning_skill_remedies x WHERE x.run_id=$1 AND x.question_id=a.question_id
                      AND (x.correct OR (x.attempt>=2 AND x.answered_at IS NOT NULL))))
 )) AS remedy_remaining,
 (SELECT count(*) FROM learning_skill_remedies WHERE run_id=$1 AND correct) AS corrected_count,
 (SELECT count(DISTINCT goal_key) FROM learning_skill_goals g JOIN learning_cycle_units u ON u.id=g.unit_id WHERE u.cycle_id=$3) AS goal_count,
 (SELECT count(DISTINCT goal_key) FROM learning_skill_goals g JOIN learning_cycle_units u ON u.id=g.unit_id WHERE u.cycle_id=$3 AND covered_answer_id IS NOT NULL) AS covered_goals,
 (SELECT count(*) FROM learning_cycle_units WHERE cycle_id=$3 AND practice_success_days=2) AS mastered_skills
 FROM learning_answers a JOIN learning_skill_evidence e ON e.answer_id=a.id WHERE a.run_id=$1")
 .bind(run.id).bind(i64::from(run.target_count)).bind(run.cycle_id).fetch_optional(&mut **tx).await.map_err(AppError::internal)
}

pub(crate) async fn groups(
    tx: &mut Tx<'_>,
    run: &RunRow,
    items: &mut [crate::learning_tasks::dto::LearningQuestion],
) -> Result<(), AppError> {
    let rows:Vec<(Uuid,i32,i32,String)>=sqlx::query_as("SELECT q.id,s.group_index,s.group_size,g.skill FROM learning_questions q JOIN learning_skill_slots s ON s.question_id=q.id JOIN learning_skill_goals g ON g.unit_id=q.cycle_unit_id WHERE q.run_id=$1").bind(run.id).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    for item in items {
        // A distractor may be a spelling target later in this batch.
        if run.state != crate::learning_tasks::dto::LearningRunState::Completed
            && let Some(feedback) = item.feedback.as_mut()
        {
            feedback.explanation = None;
        }
        if let Some((_, group, size, kind)) = rows.iter().find(|r| r.0 == item.id) {
            item.group_index = Some(*group);
            item.group_size = Some(*size);
            item.skill_kind = Some(if kind == "spelling" {
                SkillKind::Spelling
            } else {
                SkillKind::SingleChoice
            });
        }
    }
    Ok(())
}

/// A cancelled or invalidated run can only be replaced for its unused
/// allowance. The effective state may already reflect a lost source that
/// has not yet been persisted. Direct practice has no daily boundary.
pub(crate) async fn replacement_budget(
    tx: &mut Tx<'_>,
    run: &RunRow,
    state: LearningRunState,
    cycle: Uuid,
    day: NaiveDate,
) -> Result<Option<usize>, AppError> {
    if !matches!(
        state,
        LearningRunState::Cancelled | LearningRunState::Invalidated
    ) || run.cycle_id != Some(cycle)
        || run.business_day.is_some_and(|d| d != day)
    {
        return Ok(None);
    }
    let answered: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_answers WHERE run_id=$1")
        .bind(run.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(Some(
        (run.target_count as usize).saturating_sub(answered as usize),
    ))
}

/// The direct key includes the published members, settings and eligible materials.
/// Do not advertise a fresh full batch when the same scope already has progress.
pub(crate) async fn resume_preview(
    tx: &mut Tx<'_>,
    user: Uuid,
    key: &[u8],
    day: NaiveDate,
    preview: &mut SkillPreview,
) -> Result<Option<Uuid>, AppError> {
    let Some(cycle)=sqlx::query_scalar::<_,Uuid>("SELECT c.id FROM learning_tasks t JOIN learning_cycles c ON c.task_id=t.id WHERE t.user_id=$1 AND t.generation_policy='skill_v1' AND t.state='active' AND t.direct_practice_key=$2 AND c.state='active'")
 .bind(user).bind(key).fetch_optional(&mut **tx).await.map_err(AppError::internal)? else{return Ok(None)};
    let current: Option<RunRow> = sqlx::query_as(
        "SELECT * FROM learning_runs WHERE cycle_id=$1 ORDER BY started_at DESC,id DESC LIMIT 1",
    )
    .bind(cycle)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if let Some(row) = &current
        && row.state == LearningRunState::Active
    {
        let run = row.id;
        let groups:Vec<(String,i64,i64)>=sqlx::query_as("SELECT g.skill,count(*),count(*) FILTER(WHERE q.practice_kind='review') FROM learning_questions q JOIN learning_skill_goals g ON g.unit_id=q.cycle_unit_id JOIN learning_skill_slots s ON s.question_id=q.id LEFT JOIN learning_answers a ON a.question_id=q.id WHERE q.run_id=$1 AND a.id IS NULL GROUP BY s.group_index,g.skill ORDER BY s.group_index")
 .bind(run).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        preview.main_count = groups.iter().map(|g| g.1 as i32).sum();
        preview.due_count = groups.iter().map(|g| g.2 as i32).sum();
        preview.new_count = preview.main_count - preview.due_count;
        preview.groups = groups
            .into_iter()
            .map(|(kind, n, _)| SkillGroup {
                kind,
                size: n as i32,
            })
            .collect();
        return Ok(Some(run));
    }
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM learning_cycle_units WHERE cycle_id=$1")
            .bind(cycle)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    let remaining = if let Some(row) = &current {
        replacement_budget(tx, row, row.state, cycle, day).await?
    } else {
        None
    };
    let (_, mut next) = plan_batch(tx, cycle, &ids, day, remaining.unwrap_or(20)).await?;
    if remaining.is_some_and(|n| next.main_count as usize != n) {
        return Err(crate::learning_tasks::repository::conflict(
            "剩余题源不足，已保留作答记录。请重新确认来源",
        ));
    }
    next.goal_count = preview.goal_count;
    next.exclusions = std::mem::take(&mut preview.exclusions);
    next.frequencies = std::mem::take(&mut preview.frequencies);
    *preview = next;
    Ok(Some(cycle))
}

/// Redraw only the new review, never a previously issued question. The list
/// path retains its publication-bound positive meanings and selection policy.
pub(crate) async fn rotate_choices(
    tx: &mut Tx<'_>,
    id: Uuid,
    settings: &serde_json::Value,
    ranking: bool,
) -> Result<(), AppError> {
    use crate::{
        learning_tasks::repository,
        question_bank::{learning, list_choices, source},
    };
    let prior: Vec<(Uuid, Vec<Vec<u8>>)> = sqlx::query_as(
        "SELECT q.id,g.material_history FROM learning_questions q
         JOIN learning_skill_goals g ON g.unit_id=q.cycle_unit_id
         WHERE q.run_id=$1 AND q.practice_kind='review' AND g.skill='single_choice'",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if prior.is_empty() {
        return Ok(());
    }
    let context = serde_json::from_value(settings.clone()).map_err(AppError::internal)?;
    let run: RunRow = sqlx::query_as("SELECT * FROM learning_runs WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let questions = repository::questions(tx, id).await?;
    let mut pool = None;
    for (question_id, history) in prior {
        let q = questions
            .iter()
            .find(|q| q.id == question_id)
            .ok_or_else(repository::unavailable)?;
        let mut snapshot: AnswerSnapshot =
            serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
        if list_choices::is_list(&snapshot) {
            for _ in 0..2 {
                if adaptive::material(&snapshot)?.is_none_or(|v| !history.contains(&v)) {
                    break;
                }
                let mut draw = snapshot.clone();
                if !list_choices::refresh_retry(tx, q, &run, &mut draw, ranking).await? {
                    break;
                }
                snapshot = draw;
            }
        } else {
            adaptive::vary_choice(tx, &mut pool, &context, &history, &mut snapshot).await?;
            let choice = snapshot
                .choice
                .as_mut()
                .ok_or_else(repository::unavailable)?;
            learning::freeze_options(choice);
        }
        source::validate_question(
            tx,
            &snapshot
                .choice
                .as_ref()
                .ok_or_else(repository::unavailable)?
                .content,
        )
        .await?;
        sqlx::query("UPDATE learning_questions SET answer_snapshot=$2 WHERE id=$1")
            .bind(question_id)
            .bind(sqlx::types::Json(snapshot))
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    Ok(())
}
