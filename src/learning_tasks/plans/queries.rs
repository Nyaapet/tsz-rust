//! Plan views and source availability summaries, using the caller's transaction for cycle summaries.
use super::{
    CycleRow, PlanMeta, Unit, dto::*, meta, multi_select_batches, remaining_days, schedule,
    snapshot_structure, units,
};
use crate::{
    api::page_meta,
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{dto::*, mastery, question::*, repository::*, service, translation},
};
use chrono::Duration;
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use uuid::Uuid;

struct PendingCoverageUnit {
    id: Uuid,
    structure: Option<Uuid>,
    available: bool,
}

struct RunSources {
    questions: Vec<QuestionRow>,
    access: SourceAccess,
}

async fn run_sources(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
    run: &RunRow,
    cache: Option<&BoardFingerprints>,
) -> Result<RunSources, AppError> {
    let start = Instant::now();
    let questions = questions(tx, run.id).await?;
    let access = if let Some(cache) = cache {
        board_run_sources(tx, auth, lists, run, &questions, Some(cache)).await?
    } else {
        sources_for_questions(tx, auth, lists, run, &questions).await?
    };
    if start.elapsed().as_millis() >= 100 {
        tracing::info!(
            event = "plan_run_sources",
            questions = questions.len(),
            elapsed_ms = start.elapsed().as_millis() as u64
        );
    }
    Ok(RunSources { questions, access })
}

pub(super) async fn summarize(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    t: &LearningTask,
    c: &CycleRow,
    rows: &[Unit],
    current: Option<&RunRow>,
) -> Result<LearningCycle, AppError> {
    let plan_meta = meta(tx, t.id).await?;
    let view = CycleView::load(tx, auth, t, c, rows, &plan_meta, CycleRead::Full).await?;
    let current = if let Some(r) = current.filter(|r| r.state == LearningRunState::Active) {
        Some((r, run_sources(tx, auth, &t.wordlist_ids, r, None).await?))
    } else {
        None
    };
    let grace = current.as_ref().map(|(r, sources)| (*r, sources));
    Ok(view.summarize(c, rows, grace, now(tx).await?, None))
}

struct CycleView {
    mastery: bool,
    available: HashSet<Uuid>,
    replacements: HashMap<Uuid, Option<Uuid>>,
}

enum CycleRead<'a> {
    Full,
    Board {
        sources: Option<&'a mut BoardSources>,
        idle_mastery: Option<&'a mastery::CycleProgress>,
    },
}

impl CycleView {
    async fn load(
        tx: &mut Tx<'_>,
        auth: &AuthUser,
        t: &LearningTask,
        c: &CycleRow,
        rows: &[Unit],
        plan_meta: &PlanMeta,
        read: CycleRead<'_>,
    ) -> Result<Self, AppError> {
        let start = Instant::now();
        let refs: Vec<_> = rows.iter().map(|u| &u.question).collect();
        let is_board = matches!(read, CycleRead::Board { .. });
        let (sources, idle_mastery) = match read {
            CycleRead::Full => (None, None),
            CycleRead::Board {
                sources,
                idle_mastery,
            } => (sources, idle_mastery),
        };
        let full;
        let compact = sources.is_some();
        let access = if let Some(sources) = sources {
            sources.cycle(tx, &refs).await?
        } else {
            full = sources_for_units(tx, auth, &t.wordlist_ids, &refs).await?;
            &full
        };
        let sources_ms = start.elapsed().as_millis() as u64;
        let replacement_start = Instant::now();
        let multi =
            t.question_type.as_deref() == Some(crate::question_bank::learning::MULTI_SELECT);
        let stale = multi && !super::stale_targets(rows, access).is_empty();
        let version = if is_board
            && stale
            && access.practice_run.is_none()
            && access.lists.len() == t.wordlist_ids.len()
        {
            Some(super::check_in::board_version(tx, t, access, rows).await?)
        } else {
            None
        };
        let cached = if let Some(version) = &version {
            sqlx::query_scalar::<_, sqlx::types::Json<HashMap<Uuid, Option<Uuid>>>>(
                "SELECT groups_by_unit FROM study_replacement_cache WHERE cycle_id=$1 AND version=$2",
            ).bind(c.id).bind(version).fetch_optional(&mut **tx).await.map_err(AppError::internal)?
        } else {
            None
        };
        if cached.is_none()
            && version.is_some()
            && let Some(progress) = idle_mastery
        {
            // A daily mastery card exposes a capped total and a boolean, never
            // the exact number of blocked units. Prove both from live sources.
            // No current run can lend grace. Never persist this lower bound.
            let available: HashSet<_> = refs
                .iter()
                .filter(|q| access.can_practice(q))
                .map(|q| q.id)
                .collect();
            let limit = mastery_limit(t);
            let full_day = progress
                .eligible
                .iter()
                .filter(|id| available.contains(*id))
                .take(limit)
                .count()
                == limit;
            let blocked = rows.iter().any(|unit| {
                unit.practice_success_days != 2
                    && !available.contains(&unit.question.id)
                    && !unit
                        .question
                        .answer_snapshot
                        .get("multi_select")
                        .is_some_and(serde_json::Value::is_object)
            });
            if full_day && blocked {
                tracing::info!(
                    event = "study_replacements_unneeded",
                    units = rows.len(),
                    sources_ms
                );
                return Ok(Self {
                    mastery: true,
                    available,
                    replacements: HashMap::new(),
                });
            }
        }
        let refreshed;
        let (access, version) = if compact && stale && cached.is_none() {
            // Only candidate regeneration needs the full documents. Recompute
            // the stamp from the same access used to build replacements.
            refreshed = sources_for_units(tx, auth, &t.wordlist_ids, &refs).await?;
            let stamp = if refreshed.lists.len() == t.wordlist_ids.len()
                && refreshed.practice_run.is_none()
            {
                Some(super::check_in::board_version(tx, t, &refreshed, rows).await?)
            } else {
                None
            };
            (&refreshed, stamp)
        } else {
            (access, version)
        };
        let replacements = if !stale {
            HashMap::new()
        } else if let Some(groups) = cached {
            groups.0
        } else {
            let candidates = super::replacement_options(
                tx,
                t,
                c,
                plan_meta,
                rows,
                access,
                if is_board && plan_meta.generation_policy == mastery::MODE {
                    super::ReplacementUse::MasteryBoard
                } else {
                    super::ReplacementUse::Availability
                },
            )
            .await?;
            let groups = super::check_in::board_groups(&candidates);
            if let Some(version) = version {
                super::check_in::cache_groups(tx, c.id, &version, &groups).await?;
            }
            groups
        };
        if start.elapsed().as_millis() >= 100 {
            tracing::info!(
                event = "plan_cycle_sources",
                units = rows.len(),
                sources_ms,
                replacement_ms = replacement_start.elapsed().as_millis() as u64,
                replacements = replacements.len()
            );
        }
        Ok(Self {
            mastery: matches!(
                plan_meta.generation_policy.as_str(),
                mastery::MODE | crate::learning_tasks::skills::MODE
            ),
            available: refs
                .into_iter()
                .filter(|q| access.can_practice(q))
                .map(|q| q.id)
                .collect(),
            replacements,
        })
    }

    fn summarize(
        &self,
        c: &CycleRow,
        rows: &[Unit],
        current: Option<(&RunRow, &RunSources)>,
        time: chrono::DateTime<chrono::Utc>,
        mut coverage: Option<&mut Vec<PendingCoverageUnit>>,
    ) -> LearningCycle {
        let mastery = self.mastery;
        let mut available = 0;
        // A still-active attempt can lend its grace only to its own frozen questions.
        let grace = current.filter(|(run, _)| {
            run.state == LearningRunState::Active
                && run.expires_at.is_none_or(|expires| expires > time)
        });
        let mut covered = 0_i64;
        for u in rows {
            let complete = if mastery {
                u.practice_success_days == 2
            } else {
                u.covered_answer_id.is_some()
            };
            if complete {
                covered += 1;
                // Mastered units can still be due for another spaced review.
                if !mastery || coverage.is_none() {
                    continue;
                }
            }
            let id = u.question.id;
            let replacement = self.replacements.get(&id);
            let available_for_new_run = replacement.is_some() || self.available.contains(&id);
            let can_practice = available_for_new_run
                || grace.is_some_and(|(_, run)| {
                    run.questions
                        .iter()
                        .any(|q| q.cycle_unit_id == Some(id) && run.access.can_practice(q))
                });
            available += i64::from(!complete && can_practice);
            if let Some(pending) = &mut coverage {
                let structure = match replacement {
                    Some(group) => *group,
                    None => snapshot_structure(&u.question.answer_snapshot),
                };
                pending.push(PendingCoverageUnit {
                    id,
                    structure,
                    available: available_for_new_run,
                });
            }
        }
        let remaining = i64::from(c.total_count) - covered;
        Self::counts(c, covered, remaining, available)
    }

    fn counts(c: &CycleRow, covered: i64, remaining: i64, available: i64) -> LearningCycle {
        LearningCycle {
            id: c.id,
            cycle_number: c.cycle_number,
            state: c.state.clone(),
            total_count: c.total_count,
            covered_count: covered,
            remaining_count: remaining,
            available_remaining_count: available,
            blocked_count: remaining - available,
            earliest_day: c.earliest_day,
            created_at: c.created_at,
            completed_at: c.completed_at,
        }
    }
}

mod batch;
mod board;
pub(crate) use board::BoardReads;
use std::sync::Arc;

pub async fn detail(pool: &PgPool, auth: &AuthUser, id: Uuid) -> Result<LearningPlan, AppError> {
    let lists = task_lists(pool, auth, id).await?;
    batch::load(pool, auth, &lists, &[id], batch::View::Full)
        .await?
        .pop()
        .ok_or_else(|| AppError::not_found("任务不存在"))
}

fn mastery_limit(task: &LearningTask) -> usize {
    task.daily_question_count.unwrap_or(20).min(20) as usize
}

async fn plan_view(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    plan: batch::PlanRow,
    at: chrono::DateTime<chrono::Utc>,
    mut cycle_row: Option<(batch::TaskCycle, Option<&mut BoardSources>)>,
    rr: Option<RunRow>,
    progress: Option<mastery::CycleProgress>,
) -> Result<LearningPlan, AppError> {
    let batch::PlanRow { task: t, meta: m } = plan;
    let (day, _, next_day_at) = business_window(at);
    let board = cycle_row.as_ref().is_some_and(|(row, _)| row.board);
    let cache = cycle_row
        .as_ref()
        .and_then(|(_, sources)| sources.as_ref().map(|s| s.fingerprints.clone()));
    let fresh_available = cycle_row.as_ref().and_then(|(row, _)| row.fresh_available);
    let cycle_data = if fresh_available.is_some() {
        None
    } else if let Some((row, sources)) = &mut cycle_row {
        let c = &row.cycle;
        let rows = units(tx, c.id).await?;
        let view = CycleView::load(
            tx,
            auth,
            &t,
            c,
            &rows,
            &m,
            if board {
                CycleRead::Board {
                    sources: sources.take(),
                    idle_mastery: progress.as_ref().filter(|_| {
                        rr.is_none()
                            && t.task_type == LearningTaskType::Daily
                            && m.generation_policy == mastery::MODE
                    }),
                }
            } else {
                CycleRead::Full
            },
        )
        .await?;
        Some((rows, view))
    } else {
        None
    };
    let run_data = if let Some(r) = &rr {
        Some(run_sources(tx, auth, &t.wordlist_ids, r, cache.as_deref()).await?)
    } else {
        None
    };
    let c = cycle_row.as_ref().map(|(row, _)| &row.cycle);
    let current = rr.as_ref().zip(run_data.as_ref());
    let current_run = if let Some((r, data)) = current {
        Some(run_view(tx, r, &data.questions, &data.access).await?)
    } else {
        None
    };
    let grouped_daily = t.task_type == LearningTaskType::Daily
        && t.question_type.as_deref() == Some(crate::question_bank::learning::MULTI_SELECT)
        && m.generation_policy == "coverage_v1";
    let mut coverage = Vec::new();
    let cycle = if let (Some(c), Some(available)) = (c, fresh_available) {
        Some(CycleView::counts(c, 0, i64::from(c.total_count), available))
    } else if let (Some(c), Some((rows, view))) = (c, cycle_data) {
        // Only a live run with an expiry can lose its grace during source reads.
        let time = if current
            .is_some_and(|(r, _)| r.state == LearningRunState::Active && r.expires_at.is_some())
        {
            now(tx).await?
        } else {
            at
        };
        Some(view.summarize(
            c,
            &rows,
            current,
            time,
            (grouped_daily || progress.is_some()).then_some(&mut coverage),
        ))
    } else {
        None
    };
    let open = t.state == LearningTaskState::Active && t.ends_at.is_none_or(|e| e > at);
    let mut a = 0;
    let mut estimated = None;
    let mut from = None;
    let mut risk = false;
    let mut reasons = vec![];
    let (can_start, status) = if let Some(progress) = &progress {
        let c = c.expect("mastery cycle");
        let available = fresh_available.unwrap_or_else(|| {
            let ids: HashSet<_> = progress.eligible.iter().copied().collect();
            coverage
                .iter()
                .filter(|unit| unit.available && ids.contains(&unit.id))
                .count() as i64
        });
        let available = if m.generation_policy == super::super::skills::MODE {
            let allowed = coverage
                .iter()
                .filter(|u| u.available)
                .map(|u| u.id)
                .collect::<Vec<_>>();
            let remainder = if let Some((run, view)) = rr.as_ref().zip(current_run.as_ref()) {
                super::super::skills::replacement_budget(tx, run, view.state, c.id, day).await?
            } else {
                None
            };
            let supply = super::super::skills::select_units(
                tx,
                c.id,
                &allowed,
                day,
                remainder.unwrap_or(t.daily_question_count.unwrap_or(20) as usize),
            )
            .await?
            .len();
            if remainder.is_some_and(|n| supply != n) {
                0
            } else {
                supply as i64
            }
        } else {
            available
        };
        let active = current_run
            .as_ref()
            .is_some_and(|r| r.state == LearningRunState::Active);
        let done = t.task_type == LearningTaskType::Daily
            && current_run
                .as_ref()
                .is_some_and(|r| r.state == LearningRunState::Completed);
        let started = c.earliest_day <= day;
        a = if active {
            current_run
                .as_ref()
                .map_or(0, |r| i64::from(r.target_count) - r.answered_count)
        } else if open && started && !done {
            available.min(mastery_limit(&t) as i64)
        } else {
            0
        };

        (
            open && started && !done && a > 0,
            if !open {
                if t.state == LearningTaskState::Archived {
                    "archived"
                } else {
                    "schedule_ended"
                }
            } else if !started {
                "not_started"
            } else if done {
                "today_completed"
            } else if a > 0 {
                "ready"
            } else if fresh_available.is_none() && progress.eligible.is_empty() {
                "review_waiting"
            } else {
                "source_blocked"
            },
        )
    } else if let Some(c) = cycle.as_ref() {
        let started = c.earliest_day <= day;
        let active = c.state == "active";
        let grouped_longterm = t.question_type.as_deref()
            == Some(crate::question_bank::learning::MULTI_SELECT)
            && t.task_type == LearningTaskType::Longterm;
        let done = !grouped_longterm
            && current_run
                .as_ref()
                .is_some_and(|r| r.state == LearningRunState::Completed);
        let mut today_units = HashSet::new();
        if open && started && active && !done {
            if let Some(r) = current_run
                .as_ref()
                .filter(|r| r.state == LearningRunState::Active)
            {
                let data = run_data.as_ref().expect("active run sources");
                let ans = answers(tx, r.id).await?;
                for q in data
                    .questions
                    .iter()
                    .filter(|q| !ans.contains_key(&q.id) && data.access.can_practice(q))
                {
                    a += 1;
                    if grouped_daily {
                        today_units.extend(q.cycle_unit_id);
                    }
                }
            } else if grouped_daily {
                let limit = t.daily_question_count.expect("daily count") as usize;
                if let Some(first) = multi_select_batches(
                    coverage
                        .iter()
                        .filter(|unit| unit.available)
                        .map(|unit| (unit.id, unit.structure)),
                    limit,
                )
                .into_iter()
                .next()
                {
                    a = first.len() as i64;
                    today_units.extend(first);
                }
            } else {
                a = c
                    .available_remaining_count
                    .min(i64::from(t.daily_question_count.unwrap_or(c.total_count)));
            }
        }
        if let Some(n) = t.daily_question_count {
            let grouped_future_days = grouped_daily.then(|| {
                multi_select_batches(
                    coverage
                        .iter()
                        .filter(|unit| !today_units.contains(&unit.id))
                        .map(|unit| ((), unit.structure)),
                    n as usize,
                )
                .len() as i64
            });
            if c.remaining_count == 0 {
                estimated = Some(0);
                from = Some(day);
            } else if open && c.blocked_count == 0 {
                estimated = Some(grouped_future_days.map_or_else(
                    || remaining_days(c.remaining_count, i64::from(n), a),
                    |future| future + i64::from(a > 0),
                ));
                from = Some(if a > 0 {
                    day
                } else {
                    (day + Duration::days(1)).max(c.earliest_day)
                });
            }
            if let Some(end) = m.end_date {
                let future = (end - day.max(c.earliest_day - Duration::days(1)))
                    .num_days()
                    .max(0);
                risk = grouped_future_days.map_or_else(
                    || a + future * i64::from(n) < c.remaining_count,
                    |days| future < days,
                );
            }
        }
        if c.blocked_count > 0 {
            reasons.push(format!(
                "有 {} 题待恢复，暂无法预计整轮完成时间",
                c.blocked_count
            ));
        }
        (
            a > 0,
            if t.state == LearningTaskState::Archived {
                "archived"
            } else if !open {
                "schedule_ended"
            } else if c.state == "completed" {
                "cycle_completed"
            } else if !started {
                "not_started"
            } else if done {
                "today_completed"
            } else if a == 0 {
                "source_blocked"
            } else {
                "ready"
            },
        )
    } else {
        let can = open
            && current_run
                .as_ref()
                .is_none_or(|r| r.state == LearningRunState::Active);
        (
            can,
            if !open {
                "archived"
            } else if can {
                "ready"
            } else {
                "today_completed"
            },
        )
    };
    if m.generation_policy==super::super::skills::MODE && let Some(cycle)=&cycle
       && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM learning_cycle_units u JOIN learning_skill_goals g ON g.unit_id=u.id WHERE u.cycle_id=$1 AND g.skill IN ('single_choice','multi_select') AND covered_answer_id IS NOT NULL AND practice_next_day IS NULL)")
       .bind(cycle.id).fetch_one(&mut **tx).await.map_err(AppError::internal)?{
        reasons.push("部分选择题缺少不同的选项组合，已暂停重复验证。题源更新后可重新确认来源。".into());
    }
    let mastery = progress.map(|p| p.summary);
    let can_next = m.generation_policy != super::super::adaptive::MODE
        && mastery.is_none()
        && open
        && cycle.as_ref().is_some_and(|c| c.state == "completed");
    let can_restart = m.generation_policy != super::super::adaptive::MODE
        && mastery.is_none()
        && open
        && cycle
            .as_ref()
            .is_some_and(|c| c.state == "active" && c.blocked_count > 0);
    let kind = t.question_type.as_deref().unwrap_or("spelling_zh_to_en");
    let choice = crate::question_bank::learning::is_choice(Some(kind));
    let mixed = choice
        && !crate::question_bank::learning::is_strict(m.choice_policy.as_deref())
        && (m.choice_policy.as_deref() == Some(crate::question_bank::learning::MIXED_POLICY)
            || c.as_ref()
                .is_some_and(|c| c.generation_version == WORDLIST_GENERATION_VERSION));
    let mut question_types = if m.follow_along_mode.as_deref() == Some("only_v1")
        || m.translation_mode.as_deref() == Some("only_v1")
    {
        vec![]
    } else if kind == crate::question_bank::learning::MULTI_SELECT {
        use crate::question_bank::learning as choice;
        let mut kinds = vec![kind.into()];
        if choice::multi_allows_single(m.choice_policy.as_deref()) {
            kinds.push(choice::CHOICE_EN_TO_ZH.into());
        }
        if choice::multi_allows_spelling(m.choice_policy.as_deref()) {
            kinds.push("spelling_zh_to_en".into());
        }
        kinds
    } else if mixed {
        vec!["spelling_zh_to_en".into(), kind.into()]
    } else {
        vec![kind.into()]
    };
    if m.follow_along_mode.is_some() {
        question_types.push("follow_along".into());
    }
    if m.translation_mode.is_some() {
        question_types.push(translation::KIND.into());
    }
    if let Some(config) = &m.skill_text_config {
        use crate::learning_tasks::skills::SkillKind::*;
        use crate::question_bank::learning as choice;
        question_types = config
            .question_types
            .iter()
            .map(|k| {
                match k {
                    SingleChoice => choice::CHOICE_EN_TO_ZH,
                    Spelling => choice::FORM_SPELLING,
                    Dictation => "dictation",
                    MultiSelect => choice::MULTI_SELECT,
                    Translation => translation::KIND,
                }
                .to_owned()
            })
            .collect();
    }
    Ok(LearningPlan {
        question_types: Some(question_types),
        mastery,
        task: t,
        mode: m.generation_policy.clone(),
        schedule: schedule(&m),
        sources: Vec::new(),
        current_cycle: cycle,
        current_run,
        today_available_count: a,
        estimated_learning_days: estimated,
        estimate_from_day: from,
        schedule_at_risk: risk,
        status: status.into(),
        can_start,
        can_start_next_cycle: can_next,
        can_restart_blocked_cycle: can_restart,
        reasons,
        server_time: at,
        business_day: day,
        next_day_at,
        timezone: "Asia/Shanghai".into(),
    })
}

pub struct PlanFilter {
    pub unsupported_types: Vec<&'static str>,
    pub include_adaptive: bool,
    pub include_skills: bool,
    pub include_text: bool,
    pub include_dictation: bool,
    pub include_mastery: bool,
    pub include_configured: bool,
    pub include_follow_along: bool,
    pub include_translation: bool,
}

pub(super) async fn page_rows(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    state: LearningTaskState,
    p: u32,
    s: u32,
    filter: &PlanFilter,
    include_direct: bool,
) -> Result<Vec<(Uuid, Vec<Uuid>)>, AppError> {
    // The home page can resume wordlist practice, but it must not take up a personal task slot.
    sqlx::query_as(
        "SELECT id,wordlist_ids FROM learning_tasks
         WHERE user_id=$1 AND state=$2 AND private_practice.readable(user_id,wordlist_ids)
            AND NOT EXISTS(SELECT FROM starter_plans sp WHERE sp.task_id=learning_tasks.id)
            AND question_type <> ALL($3::text[]) AND ($4 OR generation_policy<>'mastery_v1')
            AND ($5 OR choice_policy IS DISTINCT FROM 'mixed_tiered_v1')
            AND ($6 OR follow_along_mode IS NULL) AND ($7 OR translation_mode IS NULL)
            AND ($8 OR direct_practice_key IS NULL) AND ($11 OR generation_policy<>'adaptive_v1') AND ($12 OR generation_policy<>'skill_v1') AND ($13 OR skill_text_config IS NULL) AND ($14 OR NOT COALESCE(skill_text_config->'question_types' ? 'dictation',false))
         ORDER BY created_at DESC,id DESC LIMIT $9 OFFSET $10",
    )
    .bind(auth.subject)
    .bind(state)
    .bind(&filter.unsupported_types)
    .bind(filter.include_mastery)
    .bind(filter.include_configured)
    .bind(filter.include_follow_along)
    .bind(filter.include_translation)
    .bind(include_direct)
    .bind(i64::from(s))
    .bind(i64::from(p - 1) * i64::from(s))
    .bind(filter.include_adaptive)
    .bind(filter.include_skills).bind(filter.include_text).bind(filter.include_dictation)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}

// Reuse capability filtering and ordered private-practice grant boundaries.
// Board summaries omit source cards and do not stop at the first ready item.
pub(super) async fn board_plans(
    app: &crate::state::AppState,
    auth: &AuthUser,
    rows: Vec<(Uuid, Vec<Uuid>)>,
    history: bool,
    activity: &[super::study::Activity],
    day: chrono::NaiveDate,
    requested: Instant,
) -> Result<Vec<Arc<LearningPlan>>, AppError> {
    let pool = &app.pool;
    let state = if history {
        LearningTaskState::Archived
    } else {
        LearningTaskState::Active
    };
    let mut visible: HashMap<_, _> = rows.into_iter().collect();
    let mut groups = HashMap::<Vec<Uuid>, Vec<Uuid>>::new();
    let mut direct = Vec::new();
    for m in activity {
        let Some(lists) = visible.remove(&m.id) else {
            continue;
        };
        if m.direct {
            direct.push((lists, m.id));
        } else {
            groups.entry(lists).or_default().push(m.id);
        }
    }
    let ordinary = async {
        let mut items = Vec::new();
        for (lists, ids) in groups {
            for chunk in ids.chunks(50) {
                let key = board::BatchKey {
                    student: auth.subject,
                    security_version: auth.security_version,
                    day,
                    history,
                    lists: lists.clone(),
                    tasks: chunk.to_vec(),
                };
                match app.board_reads.load(pool, auth, key, requested).await {
                    Ok(plans) => items.extend(plans.into_iter().filter(|p| p.task.state == state)),
                    Err(err) if err.status_code() == axum::http::StatusCode::NOT_FOUND => continue,
                    Err(err) => return Err(err),
                }
            }
        }
        Ok(items)
    };
    let resume = async {
        // Only the first eligible direct run can win the resume slot.
        for (lists, id) in direct {
            match batch::load(
                pool,
                auth,
                &lists,
                &[id],
                batch::View::Board(&app.board_reads.fingerprints),
            )
            .await
            {
                Ok(plans) => {
                    if let Some(plan) = plans.into_iter().find(|p| {
                        p.task.state == state
                            && p.can_start
                            && p.current_run
                                .as_ref()
                                .is_some_and(|r| r.state == LearningRunState::Active)
                    }) {
                        return Ok(Some(Arc::new(plan)));
                    }
                }
                Err(e) if e.status_code() == axum::http::StatusCode::NOT_FOUND => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    };
    let (mut items, resumed) = tokio::try_join!(ordinary, resume)?;
    items.extend(resumed);
    Ok(items)
}

pub(super) async fn featured(
    pool: &PgPool,
    auth: &AuthUser,
    filter: PlanFilter,
) -> Result<Option<LearningPlan>, AppError> {
    let mut tx = begin_plan_read(pool, auth, &[]).await?;
    let rows = page_rows(
        &mut tx,
        auth,
        LearningTaskState::Active,
        1,
        20,
        &filter,
        true,
    )
    .await?;
    tx.commit().await.map_err(AppError::internal)?;
    // Only adjacent plans can be batched without changing the home page's priority.
    let mut first = None;
    for group in rows.chunk_by(|a, b| a.1 == b.1) {
        let ids: Vec<_> = group.iter().map(|row| row.0).collect();
        let plans = match batch::load(pool, auth, &group[0].1, &ids, batch::View::Featured).await {
            Ok(plans) => plans,
            Err(error) if error.status_code() == axum::http::StatusCode::NOT_FOUND => continue,
            Err(error) => return Err(error),
        };
        for plan in plans {
            if plan.can_start {
                return Ok(Some(plan));
            }
            first.get_or_insert(plan);
        }
    }
    Ok(first)
}

pub async fn list(
    pool: &PgPool,
    auth: &AuthUser,
    query: LearningPageQuery,
    filter: PlanFilter,
) -> Result<LearningPlanPage, AppError> {
    let (p, s) = page(&query)?;
    let started = Instant::now();
    let mut tx = begin_plan_read(pool, auth, &[]).await?;
    let state = query.state.unwrap_or(LearningTaskState::Active);
    let mut total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM learning_tasks
         WHERE user_id=$1 AND state=$2 AND private_practice.readable(user_id,wordlist_ids)
            AND NOT EXISTS(SELECT FROM starter_plans sp WHERE sp.task_id=learning_tasks.id)
            AND direct_practice_key IS NULL
            AND ($8 OR generation_policy<>'skill_v1') AND ($9 OR skill_text_config IS NULL) AND ($10 OR NOT COALESCE(skill_text_config->'question_types' ? 'dictation',false)) AND question_type <> ALL($3::text[]) AND ($4 OR generation_policy<>'mastery_v1')
            AND ($5 OR choice_policy IS DISTINCT FROM 'mixed_tiered_v1')
            AND ($6 OR follow_along_mode IS NULL) AND ($7 OR translation_mode IS NULL)",
    )
    .bind(auth.subject)
    .bind(state)
    .bind(&filter.unsupported_types)
    .bind(filter.include_mastery)
    .bind(filter.include_configured)
    .bind(filter.include_follow_along)
    .bind(filter.include_translation)
    .bind(filter.include_skills).bind(filter.include_text).bind(filter.include_dictation)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let page_rows = page_rows(&mut tx, auth, state, p, s, &filter, false).await?;
    tx.commit().await.map_err(AppError::internal)?;
    let pagination_ms = started.elapsed().as_millis() as u64;
    // A private practice grant changes the transaction-local publication view.
    // Only plans with the exact same ordered lists can share a transaction.
    let mut groups = HashMap::<&[Uuid], Vec<Uuid>>::new();
    for (id, lists) in &page_rows {
        groups.entry(lists).or_default().push(*id);
    }
    let mut loaded = HashMap::new();
    for (lists, ids) in &groups {
        match batch::load(pool, auth, lists, ids, batch::View::Full).await {
            Ok(plans) => loaded.extend(plans.into_iter().map(|plan| (plan.task.id, plan))),
            // A grant may expire or be revoked after pagination.
            Err(error) if error.status_code() == axum::http::StatusCode::NOT_FOUND => {}
            Err(error) => return Err(error),
        }
    }
    let items: Vec<_> = page_rows
        .iter()
        .filter_map(|(id, _)| loaded.remove(id))
        .collect();
    total -= (page_rows.len() - items.len()) as i64;
    tracing::info!(
        event = "plan_list",
        pagination_ms,
        plans = items.len(),
        groups = groups.len(),
        elapsed_ms = started.elapsed().as_millis() as u64
    );
    Ok(LearningPlanPage {
        items,
        pagination: page_meta(p, s, total),
    })
}

pub(super) async fn cycle_by_id(
    pool: &PgPool,
    auth: &AuthUser,
    task_id: Uuid,
    id: Uuid,
) -> Result<LearningCycle, AppError> {
    let lists = task_lists(pool, auth, task_id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    let t = task(&mut tx, auth, task_id).await?;
    let c: CycleRow =
        sqlx::query_as("SELECT * FROM learning_cycles WHERE id=$1 AND task_id=$2 FOR UPDATE")
            .bind(id)
            .bind(task_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
    let rows = units(&mut tx, id).await?;
    let result = summarize(&mut tx, auth, &t, &c, &rows, None).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}

pub async fn cycles(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    query: LearningPageQuery,
) -> Result<LearningCyclePage, AppError> {
    let (p, s) = page(&query)?;
    let mut tx = begin(pool, auth, &[]).await?;
    task(&mut tx, auth, id).await?;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycles WHERE task_id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM learning_cycles WHERE task_id=$1 ORDER BY cycle_number DESC LIMIT $2 OFFSET $3").bind(id).bind(i64::from(s)).bind(i64::from(p-1)*i64::from(s)).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    let mut items = vec![];
    for cid in ids {
        items.push(cycle_by_id(pool, auth, id, cid).await?);
    }
    Ok(LearningCyclePage {
        items,
        pagination: page_meta(p, s, total),
    })
}

pub async fn history(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    query: LearningPageQuery,
) -> Result<LearningPlanRunPage, AppError> {
    let (rows, pagination) = service::history_rows(pool, auth, id, query).await?;
    Ok(LearningPlanRunPage {
        items: rows
            .into_iter()
            .map(|(run, cycle_id)| LearningPlanRun { run, cycle_id })
            .collect(),
        pagination,
    })
}
