//! Plans with the same wordlists share locks and metadata. Keep large question
//! snapshots scoped to one plan, even on a page of fifty large cycles.
use super::*;

#[derive(sqlx::FromRow)]
pub(super) struct PlanRow {
    #[sqlx(flatten)]
    pub task: LearningTask,
    #[sqlx(flatten)]
    pub meta: PlanMeta,
}

#[derive(sqlx::FromRow)]
pub(super) struct TaskCycle {
    pub board: bool,
    #[sqlx(skip)]
    pub fresh_available: Option<i64>,
    task_id: Uuid,
    #[sqlx(flatten)]
    pub cycle: CycleRow,
}

#[derive(Clone, Copy)]
pub(super) enum View<'a> {
    Full,
    Featured,
    Board(&'a Arc<BoardFingerprints>),
}

pub(super) async fn load(
    pool: &PgPool,
    auth: &AuthUser,
    lists: &[Uuid],
    ids: &[Uuid],
    view: View<'_>,
) -> Result<Vec<LearningPlan>, AppError> {
    let start = Instant::now();
    let mut tx = begin_plan_read(pool, auth, lists).await?;
    let begin_ms = start.elapsed().as_millis() as u64;
    // Match spelling_resume::preview, which can lock overlapping tasks for
    // update while both requests hold shared account locks.
    let plans: Vec<PlanRow> = sqlx::query_as(
        "SELECT id,name,task_type,wordlist_ids,daily_question_count,ends_at,state,revision,created_at,
                NULLIF(question_type,'spelling_zh_to_en') AS question_type,
                skill_text_config,generation_policy,choice_policy,follow_along_mode,translation_mode,start_date,end_date,settings_snapshot->>'cefr_level' AS plan_level
         FROM learning_tasks WHERE user_id=$1 AND id=ANY($2) AND wordlist_ids=$3
            AND (NOT $4 OR state='active')
            AND private_practice.readable(user_id,wordlist_ids)
         ORDER BY created_at DESC,id DESC FOR SHARE",
    )
    .bind(auth.subject)
    .bind(ids)
    .bind(lists)
    .bind(matches!(view, View::Featured))
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if plans.is_empty() {
        return Ok(Vec::new());
    }
    let at = now(&mut tx).await?;
    let day = business_window(at).0;
    let cycle_tasks: Vec<_> = plans
        .iter()
        .filter(|plan| plan.meta.generation_policy != "legacy_v1")
        .map(|plan| plan.task.id)
        .collect();
    let cycles: Vec<TaskCycle> = sqlx::query_as(
        "SELECT c.*, $2::boolean AS board
         FROM unnest($1::uuid[]) AS t(id)
         CROSS JOIN LATERAL (
            SELECT * FROM learning_cycles WHERE task_id=t.id
            ORDER BY cycle_number DESC LIMIT 1 FOR SHARE
         ) c",
    )
    .bind(&cycle_tasks)
    .bind(matches!(view, View::Board(_)))
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if cycles.len() != cycle_tasks.len() {
        return Err(AppError::internal(sqlx::Error::RowNotFound));
    }
    let mut cycles: HashMap<_, _> = cycles.into_iter().map(|row| (row.task_id, row)).collect();
    let task_ids: Vec<_> = plans.iter().map(|p| p.task.id).collect();
    let cycle_ids: Vec<_> = task_ids
        .iter()
        .map(|id| cycles.get(id).map(|c| c.cycle.id))
        .collect();
    let runs: Vec<RunRow> = sqlx::query_as(
        "SELECT r.* FROM unnest($1::uuid[], $2::uuid[]) AS t(id,cycle_id)
         CROSS JOIN LATERAL (
             SELECT * FROM learning_runs r WHERE r.task_id=t.id AND r.user_id=$3
                AND (t.cycle_id IS NULL OR r.cycle_id=t.cycle_id)
                AND (r.task_type='longterm' OR r.business_day=$4)
             ORDER BY r.started_at DESC,r.id DESC LIMIT 1 FOR SHARE
         ) r",
    )
    .bind(&task_ids)
    .bind(&cycle_ids)
    .bind(auth.subject)
    .bind(day)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let mut runs: HashMap<_, _> = runs.into_iter().map(|r| (r.task_id, r)).collect();
    // A pristine batch may borrow the first matching cycle's availability
    // during this read. Never share an active attempt or its deletion grace.
    let signatures: HashMap<Uuid, Vec<u8>> = if matches!(view, View::Board(_)) && cycles.len() > 1 {
        sqlx::query_as::<_, (Uuid, Vec<u8>)>(
            "SELECT b.cycle_id,b.signature FROM learning_initial_choice_batches b
             JOIN learning_cycles c ON c.id=b.cycle_id
             WHERE b.cycle_id=ANY($1) AND NOT EXISTS
                (SELECT FROM learning_runs r WHERE r.task_id=c.task_id AND r.cycle_id=b.cycle_id)",
        )
        .bind(&cycle_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .collect()
    } else {
        HashMap::new()
    };
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for plan in &plans {
        if let Some(row) = cycles.get(&plan.task.id)
            && let Some(key) = signatures.get(&row.cycle.id)
            && !seen.insert(key)
        {
            duplicates.insert(row.cycle.id);
        }
    }
    let mastery_cycles: Vec<_> = plans
        .iter()
        .filter(|p| {
            matches!(
                p.meta.generation_policy.as_str(),
                mastery::MODE | crate::learning_tasks::skills::MODE
            )
        })
        .map(|p| cycles[&p.task.id].cycle.id)
        .filter(|id| !duplicates.contains(id))
        .collect();
    let mut progress: HashMap<_, _> = mastery::progress(&mut tx, &mastery_cycles, day)
        .await?
        .into_iter()
        .map(|row| (row.cycle_id, row))
        .collect();
    let mut board_sources = if let View::Board(cache) = view
        && !cycle_tasks.is_empty()
    {
        let ids: Vec<_> = cycles
            .values()
            .map(|c| c.cycle.id)
            .filter(|id| !duplicates.contains(id))
            .collect();
        BoardSources::load(&mut tx, auth, lists, &ids, cache.clone()).await?
    } else {
        None
    };
    let legacy_levels: HashMap<_, _> = plans
        .iter()
        .filter(|p| p.meta.generation_policy == "legacy_v1")
        .map(|p| (p.task.id, p.meta.plan_level.clone()))
        .collect();
    let mut counts = HashMap::new();
    let metadata_ms = start.elapsed().as_millis() as u64 - begin_ms;
    let mut items = Vec::with_capacity(plans.len());
    for plan in plans {
        let id = plan.task.id;
        let mut cycle = cycles.remove(&id);
        let signature = cycle.as_ref().and_then(|row| signatures.get(&row.cycle.id));
        if let Some(row) = &mut cycle {
            row.fresh_available = signature.and_then(|key| counts.get(key).copied());
        }
        let mastery = cycle.as_ref().and_then(|row| {
            let id = row.cycle.id;
            if duplicates.contains(&id) {
                Some(mastery::CycleProgress {
                    cycle_id: id,
                    summary: mastery::MasterySummary {
                        new_count: i64::from(row.cycle.total_count),
                        learning_count: 0,
                        mastered_count: 0,
                        due_count: 0,
                        next_review_day: None,
                    },
                    // All units are new. The shared count is the eligible supply.
                    eligible: Vec::new(),
                })
            } else {
                progress.remove(&id)
            }
        });
        let item = plan_view(
            &mut tx,
            auth,
            plan,
            at,
            cycle.map(|row| (row, board_sources.as_mut())),
            runs.remove(&id),
            mastery,
        )
        .await?;
        if let (Some(key), Some(summary)) = (signature, &item.current_cycle) {
            counts.insert(key, summary.available_remaining_count);
        }
        let selected = matches!(view, View::Featured) && item.can_start;
        if !matches!(view, View::Featured) || items.is_empty() || selected {
            items.push(item);
        }
        if selected {
            break;
        }
    }
    if matches!(view, View::Board(_)) {
        check_legacy_starts(&mut tx, auth, lists, &mut items, &legacy_levels).await?;
    }
    // Recheck permissions after potentially slow source resolution, without
    // carrying over any run-specific deletion grace to the source cards.
    if matches!(view, View::Full) {
        let cards = source_cards(&mut tx, auth, lists).await?;
        for item in &mut items {
            item.sources.clone_from(&cards);
        }
    } else {
        crate::private_practice::authorize(&mut tx, auth.subject, lists).await?;
    }
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    tracing::info!(
        event = "plan_views",
        plans = items.len(),
        begin_ms,
        metadata_ms,
        elapsed_ms = start.elapsed().as_millis() as u64
    );
    Ok(items)
}

// Older plans have no cycle to establish availability. Check fresh starts once
// per ordered list batch, leaving frozen active runs under their own access rules.
async fn check_legacy_starts(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
    plans: &mut [LearningPlan],
    levels: &HashMap<Uuid, Option<String>>,
) -> Result<(), AppError> {
    use crate::error::ErrorCode;
    fn needs_pool(p: &LearningPlan) -> bool {
        p.mode == "legacy_v1"
            && p.task.state == LearningTaskState::Active
            && p.task.ends_at.is_none_or(|end| end > p.server_time)
            && !p.current_run.as_ref().is_some_and(|r| {
                r.state == LearningRunState::Active
                    || (r.state == LearningRunState::Completed
                        && p.task.task_type == LearningTaskType::Daily)
            })
    }
    if !plans.iter().any(needs_pool) {
        return Ok(());
    }
    let mut supplies = HashMap::new();
    for p in plans.iter_mut().filter(|p| needs_pool(p)) {
        let level = levels[&p.task.id].as_deref();
        let supply = if let Some(n) = supplies.get(&level) {
            *n
        } else {
            let supply = match service::legacy_pool(tx, auth, lists, level).await {
                Ok((pool, _, _)) => pool.candidates.len() as i64,
                // Missing sources or a pool above the legacy entry/question limits
                // disable this group only. Propagate auth and infrastructure failures.
                Err(e)
                    if matches!(
                        e.code(),
                        ErrorCode::LearningRunUnavailable | ErrorCode::InvalidRequestBody
                    ) =>
                {
                    0
                }
                Err(e) => return Err(e),
            };
            supplies.insert(level, supply);
            supply
        };
        let target = p.task.daily_question_count.map(i64::from).unwrap_or(supply);
        p.can_start = target > 0 && supply >= target;
        p.today_available_count = if p.can_start { target } else { 0 };
        p.status = if p.can_start {
            "ready"
        } else {
            "source_blocked"
        }
        .into();
    }
    Ok(())
}

async fn source_cards(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
) -> Result<Vec<LearningPlanSource>, AppError> {
    let access = sources_for_units(tx, auth, lists, &[]).await?;
    let visible: Vec<_> = access.lists.keys().copied().collect();
    sqlx::query_as(
        "SELECT l.id,w.id IS NOT NULL AS available,w.name,w.state,
            CASE WHEN w.id IS NOT NULL THEN COALESCE(u.display_name,a.display_name,'平台') END AS author_name,
            CASE WHEN w.id IS NOT NULL THEN (SELECT count(*) FROM wordlist_items WHERE wordlist_id=w.id) END AS item_count,
            (SELECT name FROM wordlist_library_nodes WHERE user_id=$3 AND wordlist_id=w.id
             AND trashed_at IS NULL ORDER BY space LIMIT 1) AS personal_note
         FROM unnest($1::uuid[]) WITH ORDINALITY l(id,pos)
         LEFT JOIN wordlists w ON w.id=l.id AND w.id=ANY($2)
         LEFT JOIN users u ON u.id=w.owner_user_id
         LEFT JOIN admins a ON a.id=w.owner_admin_id
         ORDER BY l.pos",
    )
    .bind(lists)
    .bind(visible)
    .bind(auth.subject)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}
