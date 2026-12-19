//! One immutable answer can attest several senses. No distractor is a learning target.
use super::{
    mastery::{Delta, State},
    *,
};
use crate::learning_tasks::{question::AnswerSnapshot, repository::QuestionRow};
use chrono::{Duration, NaiveDate};
use uuid::Uuid;

#[derive(sqlx::FromRow, Default)]
struct Previous {
    days: i16,
    interval_step: i16,
    history: Vec<Vec<u8>>,
    failed: bool,
    next_day: Option<NaiveDate>,
}

pub(super) async fn record(
    tx: &mut Tx<'_>,
    q: &QuestionRow,
    id: Uuid,
    a: &AnswerSnapshot,
    correct: bool,
    assisted: bool,
    day: NaiveDate,
) -> Result<(), AppError> {
    let (cycle,keys,submission):(Uuid,Vec<String>,String)=sqlx::query_as("SELECT u.cycle_id,g.recognition_keys,a.submitted_answer FROM learning_answers a JOIN learning_cycle_units u ON u.id=a.cycle_unit_id JOIN learning_skill_goals g ON g.unit_id=u.id WHERE a.id=$1").bind(id).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    let material = if !a.custom_options.is_empty() {
        super::custom::material(a)?
    } else {
        crate::learning_tasks::adaptive::material(a)?.ok_or_else(|| invalid("缺少辨义材料"))?
    };
    let mut missed = Vec::new();
    let mut confused = Vec::new();
    if let Some(m) = &a.multi_select {
        let selected: Vec<String> = if submission == crate::learning_tasks::mastery::UNKNOWN {
            vec![]
        } else {
            serde_json::from_str(&submission).map_err(AppError::internal)?
        };
        for option in &m.options {
            let chosen = selected.contains(&option.option_id);
            if !option.correct && chosen {
                confused.push(option.source.definition_id);
            }
            if option.correct && !chosen {
                let s = &option.source;
                let mut k = format!("{}:{}:{}", s.entry_id, s.pos_id, s.sense_id);
                if m.list_scoped {
                    k.push_str(&format!(":list:{}", q.source_wordlist_id));
                }
                missed.push(k);
            }
        }
    } else if !correct {
        missed.clone_from(&keys)
    }
    let mut independent = correct && !assisted;
    for key in &keys {
        let previous: Option<Previous> = sqlx::query_as(
            "SELECT * FROM learning_skill_recognition WHERE cycle_id=$1 AND goal_key=$2 FOR UPDATE",
        )
        .bind(cycle)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let mut prev = previous.unwrap_or_default();
        let mut state = State {
            days: prev.days,
            step: prev.interval_step,
            materials: prev.history.len(),
        };
        let mut next = Some(day + Duration::days(1));
        match mastery::delta(correct, !missed.contains(key)) {
            Delta::Reset => {
                state = State::default();
                prev.history.clear();
                prev.failed = true;
            }
            Delta::Keep => {
                next = prev.next_day.or(next);
            }
            Delta::Advance => {
                if assisted || prev.next_day.is_some_and(|d| d > day) {
                    independent = false;
                    next = prev.next_day.filter(|d| *d > day).or(next);
                } else if prev.history.contains(&material) {
                    independent = false;
                    next = None;
                } else {
                    prev.history.push(material.clone());
                    state.materials = prev.history.len();
                    state.advance(true, false, true, true);
                    next = Some(day + Duration::days(state.next()));
                    prev.failed = false;
                }
            }
        }
        sqlx::query("INSERT INTO learning_skill_recognition(cycle_id,goal_key,days,interval_step,history,failed,last_day,next_day)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(cycle_id,goal_key) DO UPDATE SET days=$3,interval_step=$4,history=$5,failed=$6,last_day=$7,next_day=$8")
 .bind(cycle).bind(key).bind(state.days).bind(state.step).bind(prev.history).bind(prev.failed).bind(day).bind(next).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    sqlx::query("INSERT INTO learning_skill_evidence(answer_id,independent,assisted,missed,confused) VALUES($1,$2,$3,$4,$5)").bind(id).bind(independent).bind(assisted).bind(missed).bind(confused).execute(&mut **tx).await.map_err(AppError::internal)?;
    // Keep the old unit projection for due scheduling, without linking another unit to this answer.
    sqlx::query("WITH stats AS (
 SELECT g.unit_id,min(r.days) days,min(r.interval_step) step,min(r.next_day) next_day,bool_or(r.failed) failed
 FROM learning_skill_goals g JOIN learning_cycle_units u ON u.id=g.unit_id
 JOIN learning_skill_recognition r ON r.cycle_id=u.cycle_id AND r.goal_key=ANY(g.recognition_keys)
 WHERE u.cycle_id=$1 AND g.recognition_keys && $2 GROUP BY g.unit_id
 ), updated AS (UPDATE learning_skill_goals g SET failed=s.failed,material_history=r.history FROM stats s,learning_skill_recognition r WHERE g.unit_id=s.unit_id AND r.cycle_id=$1 AND r.goal_key=g.recognition_keys[1])
 UPDATE learning_cycle_units u SET practice_success_days=s.days,practice_interval_step=s.step,practice_last_day=$3,practice_next_day=s.next_day,practice_last_success_day=CASE WHEN s.days=0 THEN NULL WHEN $4 THEN $3 ELSE practice_last_success_day END FROM stats s WHERE u.id=s.unit_id AND u.covered_answer_id IS NOT NULL")
 .bind(cycle).bind(keys).bind(day).bind(independent).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}
