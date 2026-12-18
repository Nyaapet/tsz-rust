//! Open or recover a plan run; selection, source checks and materialization share one transaction.
use super::{latest, meta, multi_select_batches, snapshot_structure, units};
use crate::{
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{dto::*, mastery, question::*, repository::*, service, translation},
    platform::hash_json as hash,
    question_bank::learning as choice_learning,
};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

pub async fn start(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: StartLearningRun,
    ranking_enabled: bool,
) -> Result<LearningRun, AppError> {
    start_with_cache(pool, auth, id, input, ranking_enabled, None).await
}

pub(super) async fn start_with_cache(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: StartLearningRun,
    ranking_enabled: bool,
    cache: Option<&super::preview_cache::PreviewCache>,
) -> Result<LearningRun, AppError> {
    let h = hash(&(id, &input))?;
    let mut receipt = begin(pool, auth, &[]).await?;
    let prior = service::start_receipt(&mut receipt, auth, input.idempotency_key, &h).await?;
    receipt.commit().await.map_err(AppError::internal)?;
    if let Some(run) = prior {
        return service::get_run(pool, auth, run).await;
    }
    let lists = task_lists(pool, auth, id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    let t = task(&mut tx, auth, id).await?;
    let m = meta(&mut tx, id).await?;
    if m.generation_policy == "legacy_v1" {
        tx.commit().await.map_err(AppError::internal)?;
        return service::start(pool, auth, id, input).await;
    }
    if let Some(run) = service::start_receipt(&mut tx, auth, input.idempotency_key, &h).await? {
        tx.commit().await.map_err(AppError::internal)?;
        return service::get_run(pool, auth, run).await;
    }
    if t.revision != input.expected_revision {
        return Err(conflict("任务版本已变化"));
    }
    let c = latest(&mut tx, id).await?;
    let at = now(&mut tx).await?;
    let (day, window_start, window_end) = business_window(at);
    if t.state != LearningTaskState::Active
        || t.ends_at.is_some_and(|e| e <= at)
        || c.earliest_day > day
    {
        return Err(unavailable());
    }
    let last: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM learning_runs WHERE task_id=$1 ORDER BY started_at DESC,id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if input.after_run_id.is_some() && input.after_run_id != last {
        return Err(conflict("已有新的练习批次，请刷新后恢复进度"));
    }
    let adaptive = m.generation_policy == super::adaptive::MODE;
    let skill = m.generation_policy == super::skills::MODE;
    let multi = t.question_type.as_deref() == Some(choice_learning::MULTI_SELECT);
    let mut recover = None;
    let mut remainder = None;
    if let Some(last) = last {
        let mut row = run(&mut tx, auth, last).await?;
        if (row.practice_mode.is_some() || multi) && row.state == LearningRunState::Active {
            let qs = questions(&mut tx, last).await?;
            let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
            let view = run_view(&mut tx, &row, &qs, &access).await?;
            if view.state != row.state {
                sqlx::query("UPDATE learning_runs SET state=$2 WHERE id=$1")
                    .bind(last)
                    .bind(view.state)
                    .execute(&mut *tx)
                    .await
                    .map_err(AppError::internal)?;
                row.state = view.state;
            }
        }
        // A replacement is a new, independently authorized batch. Preserve the
        // original answers and never charge the learner a second full quota.
        if skill
            && matches!(
                row.state,
                LearningRunState::Invalidated | LearningRunState::Cancelled
            )
            && row.cycle_id == Some(c.id)
            && row.business_day.is_none_or(|d| d == day)
        {
            let answered = answers(&mut tx, last).await?.len();
            remainder = Some((row.target_count as usize).saturating_sub(answered));
        }
        if row.state == LearningRunState::Active && row.expires_at.is_some_and(|e| e <= at) {
            sqlx::query("UPDATE learning_runs SET state='expired' WHERE id=$1")
                .bind(last)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        } else if row.cycle_id == Some(c.id)
            && (t.task_type == LearningTaskType::Longterm || row.business_day == Some(day))
            && matches!(
                row.state,
                LearningRunState::Active | LearningRunState::Completed
            )
            && ((!skill && m.generation_policy != mastery::MODE && !(multi && c.state == "active"))
                || row.state == LearningRunState::Active
                || t.task_type == LearningTaskType::Daily)
        {
            recover = Some(last);
        }
    }
    let run_id = if let Some(r) = recover {
        r
    } else {
        if c.state != "active" {
            return Err(conflict("本轮已结束，请主动开启下一轮"));
        }
        if t.task_type == LearningTaskType::Daily {
            let done:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM learning_completions WHERE task_id=$1 AND business_day=$2)").bind(id).bind(day).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
            if done {
                return Err(conflict("今日任务已完成，请下个学习日继续"));
            }
        }
        if adaptive && last.is_some() {
            return Err(conflict("词表来源已变化，请从词表重新开始"));
        }
        let mut rows = units(&mut tx, c.id).await?;
        let refs: Vec<_> = rows.iter().map(|u| &u.question).collect();
        let mut access = sources_for_units(&mut tx, auth, &lists, &refs).await?;
        let replacements = super::replacement_options(
            &mut tx,
            &t,
            &c,
            &m,
            &rows,
            &access,
            super::ReplacementUse::Materialize,
        )
        .await?;
        if !replacements.is_empty() {
            for (unit, candidate) in replacements {
                sqlx::query("UPDATE learning_cycle_units SET prompt_snapshot=$2,answer_snapshot=$3,definition_id=$4,form_ids=$5,fingerprint=$6 WHERE id=$1")
                    .bind(unit).bind(Json(&candidate.prompt)).bind(Json(&candidate.answer))
                    .bind(candidate.definition_id).bind(&candidate.form_ids).bind(hash(&candidate)?)
                    .execute(&mut *tx).await.map_err(AppError::internal)?;
            }
            rows = units(&mut tx, c.id).await?;
            let refs = rows.iter().map(|u| &u.question).collect::<Vec<_>>();
            access = sources_for_units(&mut tx, auth, &lists, &refs).await?;
        }
        let pending: Vec<_> = rows
            .iter()
            .filter(|u| u.covered_answer_id.is_none() && access.can_practice(&u.question))
            .collect();
        if pending.is_empty() && !skill && m.generation_policy != mastery::MODE {
            return Err(conflict("来源不可用，已保留本轮进度，请检查来源"));
        }
        let daily = t.task_type == LearningTaskType::Daily;
        let selected: Vec<Uuid> = if skill {
            let allowed = rows
                .iter()
                .filter(|u| access.can_practice(&u.question))
                .map(|u| u.question.id)
                .collect::<Vec<_>>();
            let chosen = super::skills::select_units(
                &mut tx,
                c.id,
                &allowed,
                day,
                remainder.unwrap_or(t.daily_question_count.unwrap_or(20) as usize),
            )
            .await?;
            if remainder.is_some_and(|n| chosen.len() != n) {
                return Err(conflict("剩余题源不足，已保留作答记录。请重新确认来源"));
            }
            chosen
        } else if adaptive {
            use rand::seq::SliceRandom;
            if pending.len() != rows.len() {
                return Err(unavailable());
            }
            let mut ids: Vec<_> = pending.iter().map(|u| u.question.id).collect();
            ids.shuffle(&mut rand::rng());
            ids
        } else if m.generation_policy == mastery::MODE {
            let eligible = if multi {
                mastery::eligible_structured(&mut tx, c.id, day).await?
            } else {
                mastery::eligible(&mut tx, c.id, day).await?
            };
            super::readiness::mastery_batch(
                eligible.into_iter().filter_map(|id| {
                    rows.iter()
                        .find(|u| u.question.id == id && access.can_practice(&u.question))
                }),
                t.daily_question_count,
                |u| {
                    (
                        u.question.entry_id,
                        u.question
                            .custom_item_id
                            .map(|item| (u.question.source_wordlist_id, item)),
                    )
                },
            )
            .map(|u| u.question.id)
            .collect()
        } else if multi {
            let limit = t.daily_question_count.map_or(usize::MAX, |n| n as usize);
            multi_select_batches(
                pending.into_iter().map(|unit| {
                    (
                        unit.question.id,
                        snapshot_structure(&unit.question.answer_snapshot),
                    )
                }),
                limit,
            )
            .into_iter()
            .next()
            .unwrap_or_default()
        } else if daily {
            pending
                .iter()
                .take(t.daily_question_count.expect("daily count") as usize)
                .map(|u| u.question.id)
                .collect()
        } else {
            // Long-term runs recheck current source availability during materialization.
            // A pre-cutover unit must never copy a retired target or option into a new run.
            let retired: Vec<Uuid> = sqlx::query_scalar(
                "SELECT u.id FROM learning_cycle_units u WHERE u.cycle_id=$1 AND EXISTS (
                    SELECT 1 FROM (
                        SELECT u.entry_id AS id
                        UNION ALL
                        SELECT (o #>> '{candidate,source,entry_id}')::uuid
                          FROM jsonb_array_elements(u.answer_snapshot #> '{choice,content,options}') o
                    ) refs JOIN learning_source.identities i ON i.legacy_id=refs.id
                )",
            ).bind(c.id).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
            let retired: std::collections::HashSet<_> = retired.into_iter().collect();
            let mut selected = Vec::new();
            for unit in rows
                .iter()
                .filter(|u| !retired.contains(&u.question.id) && valid_question(&u.question))
            {
                if !access.available(&unit.question) {
                    return Err(conflict("来源不可用，已保留本轮进度，请检查来源"));
                }
                selected.push(unit.question.id);
            }
            selected
        };
        if selected.is_empty() {
            return Err(conflict("本次已无新词或到期复习，请按下次复习日期继续"));
        }
        let choice_task = choice_learning::is_choice(t.question_type.as_deref());
        if choice_task {
            let selected_units: Vec<_> = rows
                .iter()
                .filter(|u| {
                    selected.contains(&u.question.id)
                        && (!(multi || adaptive || skill)
                            || u.question
                                .answer_snapshot
                                .get("choice")
                                .is_some_and(serde_json::Value::is_object))
                })
                .map(|u| &u.question)
                .filter(|q| {
                    q.answer_snapshot.get("follow_along").is_none()
                        && q.answer_snapshot.get("translation").is_none()
                })
                .collect();
            let settings =
                serde_json::from_value(c.settings_snapshot.clone()).map_err(AppError::internal)?;
            let prepared = if let Some(cache) = cache.filter(|_| {
                last.is_none()
                    && t.question_type.as_deref() == Some(choice_learning::CHOICE_EN_TO_ZH)
                    && choice_learning::is_strict(m.choice_policy.as_deref())
            }) {
                cache
                    .first_batch(&mut tx, auth.subject, c.id, &settings, &access)
                    .await?
            } else {
                Vec::new()
            };
            choice_learning::materialize(
                &mut tx,
                &selected_units,
                &prepared,
                &settings,
                c.generation_version == WORDLIST_GENERATION_VERSION
                    && !skill
                    && (if multi {
                        choice_learning::multi_allows_spelling(m.choice_policy.as_deref())
                    } else {
                        !choice_learning::is_strict(m.choice_policy.as_deref())
                    }),
                multi || t.question_type.as_deref() == Some(choice_learning::CHOICE_EN_TO_ZH),
                multi,
            )
            .await?;
        }
        let run_id = Uuid::now_v7();
        let expires = daily.then(|| t.ends_at.map_or(window_end, |e| e.min(window_end)));
        sqlx::query("INSERT INTO learning_runs(id,task_id,user_id,task_revision,task_type,business_day,window_start,window_end,expires_at,settings_snapshot,seed,target_count,state,generation_version,grading_version,cycle_id,question_type,practice_mode) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,'active',$13,$14,$15,$16,$17)")
  .bind(run_id).bind(id).bind(auth.subject).bind(t.revision).bind(t.task_type).bind(daily.then_some(day)).bind(daily.then_some(window_start)).bind(daily.then_some(window_end)).bind(expires).bind(&c.settings_snapshot).bind(Uuid::now_v7()).bind(selected.len() as i32).bind(&c.generation_version).bind(if c.generation_version == WORDLIST_GENERATION_VERSION && choice_task {WORDLIST_GRADING_VERSION} else {&c.grading_version}).bind(c.id).bind(t.question_type.as_deref().unwrap_or("spelling_zh_to_en")).bind((skill || adaptive || m.generation_policy==mastery::MODE).then_some(&m.generation_policy)).execute(&mut *tx).await.map_err(AppError::internal)?;
        sqlx::query("INSERT INTO learning_questions(id,run_id,cycle_id,cycle_unit_id,position,source_wordlist_id,source_revision,source_membership_id,source_public_generation,entry_id,entry_archive_generation,publication_id,pos_id,sense_id,definition_id,form_ids,unit_key,prompt_snapshot,answer_snapshot,fingerprint,custom_item_id,practice_kind) SELECT gen_random_uuid(),$1,cycle_id,id,(row_number() OVER(ORDER BY array_position($2::uuid[],id))-1)::integer,source_wordlist_id,source_revision,source_membership_id,source_public_generation,entry_id,entry_archive_generation,publication_id,pos_id,sense_id,definition_id,form_ids,unit_key,prompt_snapshot,answer_snapshot,fingerprint,custom_item_id,CASE WHEN covered_answer_id IS NULL THEN 'new' ELSE 'review' END FROM learning_cycle_units WHERE id=ANY($2) ORDER BY position").bind(run_id).bind(&selected).execute(&mut *tx).await.map_err(AppError::internal)?;
        if adaptive {
            sqlx::query("UPDATE learning_questions SET adaptive_round=1 WHERE run_id=$1")
                .bind(run_id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        }
        if multi {
            mastery::prepare_review(
                &mut tx,
                run_id,
                choice_learning::multi_allows_spelling(m.choice_policy.as_deref()),
            )
            .await?;
        }
        if choice_task {
            crate::question_bank::list_choices::refresh_run(
                &mut tx,
                run_id,
                &c.settings_snapshot,
                t.question_type.as_deref() == Some(choice_learning::CHOICE),
                ranking_enabled,
            )
            .await?;
        }
        if m.translation_mode.is_some() && m.generation_policy == mastery::MODE {
            translation::rotate_review_examples(&mut tx, run_id).await?;
        }
        if skill {
            if choice_task {
                super::skills::rotate_choices(
                    &mut tx,
                    run_id,
                    &c.settings_snapshot,
                    ranking_enabled,
                )
                .await?;
            }
            super::skills::freeze_slots(&mut tx, run_id, c.id).await?;
        }
        if choice_task && (skill || m.generation_policy == mastery::MODE) {
            shuffle_review_choices(&mut tx, id, run_id).await?;
        }
        run_id
    };
    let row = run(&mut tx, auth, run_id).await?;
    let qs = questions(&mut tx, run_id).await?;
    let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
    let ans = answers(&mut tx, run_id).await?;
    if row.state == LearningRunState::Active && !has_answerable_question(&qs, &ans, &access) {
        return Err(unavailable());
    }
    service::save_start(&mut tx, auth, id, run_id, &input, h).await?;
    let view = run_view(&mut tx, &row, &qs, &access).await?;
    if access.practice_run.is_some() {
        crate::private_practice::authorize(&mut tx, auth.subject, &lists).await?;
    }
    learner(&mut tx, auth).await?;
    let end = now(&mut tx).await?;
    if row.state == LearningRunState::Active
        && (row.expires_at.is_some_and(|e| e <= end) || business_window(end).0 < c.earliest_day)
    {
        return Err(unavailable());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(view)
}

async fn shuffle_review_choices(
    tx: &mut Tx<'_>,
    task_id: Uuid,
    run_id: Uuid,
) -> Result<(), AppError> {
    let questions = sqlx::query_as::<
        _,
        (
            Uuid,
            Json<AnswerSnapshot>,
            Option<Json<choice_learning::ChoiceSnapshot>>,
        ),
    >(
        "SELECT current_question.id, current_question.answer_snapshot, previous.choice
         FROM learning_questions current_question
         LEFT JOIN LATERAL (
             SELECT prior_question.answer_snapshot->'choice' AS choice
             FROM learning_runs prior_run
             JOIN learning_questions prior_question ON prior_question.run_id=prior_run.id
              AND prior_question.unit_key=current_question.unit_key
             WHERE prior_run.task_id=$2 AND prior_run.id<>$1
               AND prior_question.cycle_unit_id=current_question.cycle_unit_id
               AND prior_question.practice_kind<>'retry'
               AND jsonb_typeof(prior_question.answer_snapshot->'choice')='object'
             ORDER BY prior_run.started_at DESC, prior_run.id DESC
             LIMIT 1
         ) previous ON true
         WHERE current_question.run_id=$1 AND current_question.practice_kind='review'
           AND jsonb_typeof(current_question.answer_snapshot->'choice')='object'",
    )
    .bind(run_id)
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if questions.is_empty() {
        return Ok(());
    }

    let mut ids = Vec::with_capacity(questions.len());
    let mut answers = Vec::with_capacity(questions.len());
    for (id, mut answer, previous) in questions {
        let previous_correct_position = previous.and_then(|choice| {
            choice
                .options
                .iter()
                .position(|option| option.option_id == choice.correct_option_id)
        });
        choice_learning::shuffle_answer(&mut answer.0, previous_correct_position);
        ids.push(id);
        answers.push(answer);
    }
    sqlx::query(
        "UPDATE learning_questions q SET answer_snapshot=updates.answer
         FROM unnest($1::uuid[], $2::jsonb[]) AS updates(id, answer)
         WHERE q.id=updates.id AND q.run_id=$3",
    )
    .bind(&ids)
    .bind(&answers)
    .bind(run_id)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}
