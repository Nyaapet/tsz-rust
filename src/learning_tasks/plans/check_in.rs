//! Recompute only the affected multi-select targets, with the same availability
//! projection as plan cards. Keep grouping metadata, never a new question or answer.
use super::*;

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
        "SELECT t.* FROM learning_tasks t
         WHERE t.task_type='daily' AND t.question_type='multi_select_en_to_zh'
           AND t.state='active' AND (t.ends_at IS NULL OR t.ends_at>clock_timestamp())
           AND NOT EXISTS (SELECT FROM private_practice.grants g WHERE g.wordlist_id=ANY(t.wordlist_ids))
           AND t.id IN (
               SELECT c.task_id FROM learning_cycles c JOIN learning_cycle_units u ON u.cycle_id=c.id
               WHERE c.state='active' AND check_in_dependencies(u.answer_snapshot) @> ARRAY[$1::uuid]
               UNION ALL SELECT task_id FROM check_in_replacements WHERE dependencies @> ARRAY[$1::uuid]
           ) ORDER BY t.id")
        .bind(entry).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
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
        let rows = units(tx, cycle.id).await?;
        let questions: Vec<_> = rows.iter().map(|u| &u.question).collect();
        let access = projection_sources(tx, user_id, &task.wordlist_ids, &questions).await?;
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
        sqlx::query(
            "INSERT INTO check_in_replacements(task_id,cycle_id,groups_by_unit,dependencies)
             VALUES($1,$2,$3,$4) ON CONFLICT(task_id) DO UPDATE SET cycle_id=excluded.cycle_id,
                groups_by_unit=excluded.groups_by_unit,dependencies=excluded.dependencies",
        )
        .bind(task.id)
        .bind(cycle.id)
        .bind(sqlx::types::Json(groups))
        .bind(Vec::from_iter(dependencies))
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    Ok(())
}
