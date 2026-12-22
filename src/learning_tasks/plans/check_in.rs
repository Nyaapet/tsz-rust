//! Recompute only the affected multi-select targets, with the same availability
//! projection as plan cards. Keep grouping metadata, never a new question or answer.
use super::*;
use std::collections::HashMap;

pub(super) fn board_groups(candidates: &HashMap<Uuid, Candidate>) -> HashMap<Uuid, Option<Uuid>> {
    candidates
        .iter()
        .map(|(id, candidate)| {
            (
                *id,
                candidate
                    .answer
                    .multi_select
                    .as_ref()
                    .map(|m| m.structure_id),
            )
        })
        .collect()
}

// A new distractor can turn an empty result into a usable one. Invalidate
// both positive and negative results on any catalogue or source revision.
pub(super) async fn board_version(
    tx: &mut Tx<'_>,
    task: &LearningTask,
    access: &SourceAccess,
    rows: &[Unit],
) -> Result<serde_json::Value, AppError> {
    let lists: Vec<_> = task
        .wordlist_ids
        .iter()
        .map(|id| (id, access.lists.get(id)))
        .collect();
    let mut targets: Vec<_> = stale_targets(rows, access).into_values().collect();
    targets.sort_unstable();
    // The single-choice catalogue counter does not cover asynchronous
    // multi-select reviews or the formal evidence and spelling labels.
    // Scope review material to this cycle and store only its digest.
    let publications: Vec<_> = rows
        .iter()
        .filter_map(|u| u.question.publication_id)
        .collect();
    let inputs = board_inputs(tx, &publications).await?;
    Ok(serde_json::json!([
        2,
        inputs,
        task.revision,
        lists,
        targets
    ]))
}

async fn board_inputs(tx: &mut Tx<'_>, publications: &[Uuid]) -> Result<String, AppError> {
    let inputs: String = sqlx::query_scalar(
        "SELECT encode(sha256(convert_to(jsonb_build_array(
            (SELECT coalesce(sum(revision),0) FROM learning_source.choice_preview_catalogue_version),
            (SELECT revision FROM dictionary.multiselect_evidence_release),
            (SELECT jsonb_build_array(c.input_sha256,c.source_version,c.parser_version)
               FROM dictionary.content_imports c JOIN dictionary.datasets d ON d.id=c.dataset_id
              WHERE d.status='active'),
            (SELECT jsonb_agg(jsonb_build_array(code,name_zh) ORDER BY code) FROM catalog.sub_parts_of_speech),
            (SELECT jsonb_agg(jsonb_build_array(cache_key,result,pending) ORDER BY cache_key)
               FROM learning_source.multiselect_review_jobs WHERE publication_id=ANY($1))
        )::text, 'UTF8')), 'hex')",
    ).bind(publications).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    Ok(inputs)
}

pub(super) async fn cache_groups(
    tx: &mut Tx<'_>,
    cycle: Uuid,
    version: &serde_json::Value,
    groups: &HashMap<Uuid, Option<Uuid>>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO study_replacement_cache(cycle_id,version,groups_by_unit)
         VALUES($1,$2,$3) ON CONFLICT(cycle_id) DO UPDATE SET
         version=excluded.version,groups_by_unit=excluded.groups_by_unit
         WHERE study_replacement_cache.version<>excluded.version",
    )
    .bind(cycle)
    .bind(version)
    .bind(sqlx::types::Json(groups))
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Affected {
    user_id: Uuid,
    #[sqlx(flatten)]
    task: LearningTask,
    #[sqlx(flatten)]
    plan: PlanMeta,
}

pub(crate) async fn refresh_check_in_replacements(
    tx: &mut Tx<'_>,
    entry: Uuid,
) -> Result<(), AppError> {
    // Most workspaces have no active daily multi-select plans. Avoid
    // searching the question snapshots on that common publication path.
    let needed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM learning_tasks WHERE task_type='daily'
          AND question_type='multi_select_en_to_zh' AND state='active')",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if !needed {
        return Ok(());
    }
    let affected: Vec<Affected> = sqlx::query_as(
        "SELECT t.*,t.settings_snapshot->>'cefr_level' AS plan_level FROM learning_tasks t
         WHERE t.task_type='daily' AND t.question_type='multi_select_en_to_zh'
           AND t.state='active' AND (t.ends_at IS NULL OR t.ends_at>clock_timestamp())
           AND NOT EXISTS (SELECT FROM private_practice.grants g WHERE g.wordlist_id=ANY(t.wordlist_ids))
           AND t.id IN (
               SELECT c.task_id FROM learning_cycles c JOIN learning_cycle_units u ON u.cycle_id=c.id
               WHERE c.state='active' AND check_in_dependencies(u.answer_snapshot) @> ARRAY[$1::uuid]
               UNION ALL SELECT task_id FROM check_in_replacements WHERE dependencies @> ARRAY[$1::uuid]
           ) ORDER BY t.id")
        .bind(entry).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    project(tx, affected, Projection::Publication).await
}

// Existing plans may have lost an option before this migration was installed.
// Visit only active cycles with a missing result and stale multi-select items.
// A stored empty map is a computed result, not a reason to repeat the work.
pub(crate) async fn backfill_replacements(pool: &PgPool) -> Result<(), AppError> {
    let mut cursor = None::<Uuid>;
    loop {
        let mut tx = pool.begin().await.map_err(AppError::internal)?;
        let batch:Vec<Affected>=sqlx::query_as(
            "SELECT t.*,t.settings_snapshot->>'cefr_level' AS plan_level FROM learning_tasks t JOIN learning_cycles c ON c.task_id=t.id AND c.state='active'
             WHERE ($1::uuid IS NULL OR t.id>$1) AND t.task_type='daily' AND t.question_type='multi_select_en_to_zh'
               AND t.state='active' AND (t.ends_at IS NULL OR t.ends_at>clock_timestamp())
               AND NOT EXISTS(SELECT FROM private_practice.grants g WHERE g.wordlist_id=ANY(t.wordlist_ids))
               AND (NOT EXISTS(SELECT FROM check_in_replacements x WHERE x.task_id=t.id AND x.cycle_id=c.id)
                    OR NOT EXISTS(SELECT FROM study_replacement_cache b WHERE b.cycle_id=c.id))
               AND EXISTS(SELECT FROM learning_cycle_units u WHERE u.cycle_id=c.id
                     AND u.answer_snapshot->>'multi_select' IS NOT NULL
                     AND NOT check_in_available(u.answer_snapshot,true))
             ORDER BY t.id LIMIT 16")
            .bind(cursor).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
        let Some(last) = batch.last() else {
            return Ok(());
        };
        cursor = Some(last.task.id);
        project(&mut tx, batch, Projection::Backfill).await?;
        tx.commit().await.map_err(AppError::internal)?;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Projection {
    Publication,
    Backfill,
    BoardOnly,
}

async fn project(
    tx: &mut Tx<'_>,
    affected: Vec<Affected>,
    mode: Projection,
) -> Result<(), AppError> {
    for Affected {
        user_id,
        task,
        plan,
    } in affected
    {
        let cycle: Option<CycleRow> =
            sqlx::query_as("SELECT * FROM learning_cycles WHERE task_id=$1 AND state='active'")
                .bind(task.id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(AppError::internal)?;
        let Some(cycle) = cycle else { continue };
        let catalogue = preview_cache::catalogue_version(tx).await?;
        let rows = units(tx, cycle.id).await?;
        let questions: Vec<_> = rows.iter().map(|u| &u.question).collect();
        let access = projection_sources(tx, user_id, &task.wordlist_ids, &questions).await?;
        let version = board_version(tx, &task, &access, &rows).await?;
        if mode == Projection::BoardOnly
            && (access.practice_run.is_some()
                || access.lists.len() != task.wordlist_ids.len()
                || stale_targets(&rows, &access).is_empty())
        {
            continue;
        }
        let replacements = replacement_options(
            tx,
            &task,
            &cycle,
            &plan,
            &rows,
            &access,
            ReplacementUse::Availability,
        )
        .await?;
        if access.practice_run.is_none()
            && access.lists.len() == task.wordlist_ids.len()
            && catalogue == preview_cache::catalogue_version(tx).await?
        {
            // Use the pre-computation stamp so later review results cannot
            // be attributed to a calculation which did not observe them.
            cache_groups(tx, cycle.id, &version, &board_groups(&replacements)).await?;
        }
        if mode == Projection::BoardOnly {
            continue;
        }
        let mut groups = serde_json::Map::new();
        let mut dependencies = std::collections::BTreeSet::new();
        for (unit, candidate) in replacements {
            let answer = candidate.answer;
            let group = answer.multi_select.as_ref().map(|m| m.structure_id);
            if let Some(multi) = answer.multi_select {
                dependencies.extend(multi.options.iter().map(|option| option.source.entry_id));
            }
            if let Some(choice) = answer.choice {
                dependencies.extend(
                    choice
                        .content
                        .options
                        .iter()
                        .map(|option| option.candidate.source.entry_id),
                );
            }
            groups.insert(unit.to_string(), serde_json::json!(group.unwrap_or(unit)));
        }
        // Warming a missing board cache must not rewrite an existing
        // calendar or fire its check-in refresh trigger during startup.
        sqlx::query(
            "INSERT INTO check_in_replacements(task_id,cycle_id,groups_by_unit,dependencies)
             VALUES($1,$2,$3,$4) ON CONFLICT(task_id) DO UPDATE SET cycle_id=excluded.cycle_id,
                groups_by_unit=excluded.groups_by_unit,dependencies=excluded.dependencies
             WHERE NOT $5 OR check_in_replacements.cycle_id<>excluded.cycle_id",
        )
        .bind(task.id)
        .bind(cycle.id)
        .bind(sqlx::types::Json(groups))
        .bind(Vec::from_iter(dependencies))
        .bind(mode == Projection::Backfill)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    Ok(())
}

// A catalogue change can affect a distractor without touching the task's
// recorded dependencies. Recheck one existing projection at a time. The
// handler still verifies the full stamp and handles a concurrent miss.
pub(crate) async fn warm_next_board(
    pool: &PgPool,
    after: Option<Uuid>,
) -> Result<Option<Uuid>, AppError> {
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    let next: Option<(Uuid, Option<String>, Vec<Uuid>)> = sqlx::query_as(
        "SELECT c.id,
            CASE WHEN b.version->>0='2' AND b.version->2=to_jsonb(t.revision)
              AND b.version->3=(
                SELECT jsonb_agg(jsonb_build_array(w.id,jsonb_build_array(w.revision,
                         CASE WHEN w.owner_user_id IS DISTINCT FROM t.user_id
                              THEN w.learning_public_generation END)) ORDER BY l.pos)
                FROM unnest(t.wordlist_ids) WITH ORDINALITY l(id,pos)
                JOIN wordlists w ON w.id=l.id)
            THEN b.version->>1 END,
            ARRAY(SELECT DISTINCT publication_id FROM learning_cycle_units
                WHERE cycle_id=c.id AND publication_id IS NOT NULL)
         FROM study_replacement_cache b JOIN learning_cycles c ON c.id=b.cycle_id
         JOIN learning_tasks t ON t.id=c.task_id
         WHERE ($1::uuid IS NULL OR c.id>$1) AND c.state='active' AND t.state='active'
           AND t.question_type='multi_select_en_to_zh'
           AND (t.ends_at IS NULL OR t.ends_at>clock_timestamp())
           AND NOT EXISTS (SELECT FROM private_practice.grants g WHERE g.wordlist_id=ANY(t.wordlist_ids))
         ORDER BY c.id LIMIT 1",
    ).bind(after).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
    let Some((cycle, previous, publications)) = next else {
        return Ok(None);
    };
    let current = board_inputs(&mut tx, &publications).await?;
    if previous.as_deref() != Some(&current) {
        let affected = sqlx::query_as::<_, Affected>(
            "SELECT t.*,t.settings_snapshot->>'cefr_level' AS plan_level
             FROM learning_tasks t JOIN learning_cycles c ON c.task_id=t.id
             WHERE c.id=$1 AND c.state='active' AND t.state='active'
               AND NOT EXISTS (SELECT FROM private_practice.grants g WHERE g.wordlist_id=ANY(t.wordlist_ids))
             FOR SHARE OF t,c SKIP LOCKED",
        ).bind(cycle).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
        // Avoid waiting behind a live writer and do not let one bad cycle
        // starve later cycles. Dropping this transaction rolls back all work.
        sqlx::query("SET LOCAL lock_timeout = '250ms'")
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        match tokio::time::timeout(
            std::time::Duration::from_secs(10),
            project(&mut tx, affected, Projection::BoardOnly),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    event = "study_warm_failed",
                    status = error.status_code().as_u16()
                );
                return Ok(Some(cycle));
            }
            Err(_) => {
                tracing::warn!(event = "study_warm_timeout");
                return Ok(Some(cycle));
            }
        }
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Some(cycle))
}

pub(crate) fn run_board_worker(pool: PgPool, workers: &mut crate::deployment_workers::Workers) {
    workers.spawn("learning_tasks/board_replacements", |mut stop| async move {
        let mut cursor = None;
        loop {
            let delay = if cursor.is_some() { 1 } else { 30 };
            if !crate::deployment_workers::next(
                &mut stop,
                tokio::time::sleep(std::time::Duration::from_secs(delay)),
            )
            .await
            {
                break;
            }
            match warm_next_board(&pool, cursor).await {
                Ok(next) => cursor = next,
                Err(error) => {
                    tracing::warn!(
                        event = "study_warm_failed",
                        status = error.status_code().as_u16()
                    );
                    cursor = None;
                }
            }
        }
    });
}
