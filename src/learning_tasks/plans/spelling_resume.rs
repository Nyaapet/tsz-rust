use super::*;

pub(super) async fn preview(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    input: &PreviewLearningPlan,
    allow_handwriting: bool,
) -> Result<Option<(LearningPlanPreview, Uuid)>, AppError> {
    if !input.reuse_active || input.follow_along_mode.is_some() || input.translation_mode.is_some()
    {
        return Ok(None);
    }

    let settings = learner(tx, auth).await?;
    let snapshot = serde_json::to_value(&settings).map_err(AppError::internal)?;
    let active: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT t.id, latest.id FROM learning_tasks t
         JOIN LATERAL (
             SELECT r.id,r.state,r.settings_snapshot FROM learning_runs r
             WHERE r.task_id=t.id AND r.cycle_id=(
                 SELECT c.id FROM learning_cycles c WHERE c.task_id=t.id ORDER BY c.cycle_number DESC LIMIT 1
             )
             ORDER BY r.started_at DESC,r.id DESC LIMIT 1
         ) latest ON latest.state='active' AND latest.settings_snapshot=$4
         WHERE t.user_id=$1 AND t.state='active' AND t.direct_practice_key IS NOT NULL
           AND t.wordlist_ids=$2 AND t.generation_policy=$3 AND t.follow_along_mode IS NULL
           AND t.translation_mode IS NULL
           AND (t.question_type='spelling_zh_to_en' OR ($5 AND t.question_type=$6))
         ORDER BY t.created_at DESC,t.id DESC FOR UPDATE OF t",
    )
    .bind(auth.subject)
    .bind(&input.wordlist_ids)
    .bind(input.practice_mode.as_deref().unwrap_or("coverage_v1"))
    .bind(snapshot)
    .bind(allow_handwriting)
    .bind(super::super::handwriting::KIND)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;

    for (task_id, run_id) in active {
        let row = run(tx, auth, run_id).await?;
        let items = questions(tx, run_id).await?;
        let access = sources_for_questions(tx, auth, &input.wordlist_ids, &row, &items).await?;
        let at = now(tx).await?;
        if effective_run_state(&row, &items, &access, at) != LearningRunState::Active {
            continue;
        }
        let answers = answers(tx, run_id).await?;
        let eligible_count = items
            .iter()
            .filter(|q| !answers.contains_key(&q.id) && access.can_practice(q))
            .count() as i64;
        if eligible_count == 0 {
            continue;
        }
        return Ok(Some((
            LearningPlanPreview {
                skill_preview: None,
                previous_practice: None,
                adaptive: None,
                practice_readiness: None,
                translation_count: None,
                choice: None,
                entry_count: items
                    .iter()
                    .filter_map(|q| q.entry_id)
                    .collect::<std::collections::HashSet<_>>()
                    .len() as i64,
                eligible_count,
                custom_word_count: items.iter().filter(|q| q.custom_item_id.is_some()).count()
                    as i64,
                exclusions: LearningExclusions::default(),
                settings,
                estimated_learning_days: None,
                available_learning_days: None,
                can_create: true,
                reasons: vec![],
                preview_fingerprint: digest(&(input, run_id))?,
                server_time: at,
                business_day: business_window(at).0,
                timezone: "Asia/Shanghai".into(),
            },
            task_id,
        )));
    }
    Ok(None)
}
