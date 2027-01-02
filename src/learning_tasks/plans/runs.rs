//! Open or recover a plan run; selection, source checks and materialization share one transaction.
use super::{
    dto::StartLearningRunResponse, latest, meta, multi_select_batches, snapshot_structure, units,
};
use crate::{
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::skills::{
        SkillKind,
        phases::{PhaseKind, canonical_phase_order},
    },
    learning_tasks::{dto::*, mastery, question::*, repository::*, service, translation},
    platform::hash_json as hash,
    question_bank::learning as choice_learning,
};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

struct SkillPhaseMaterialization {
    ordered_units: Vec<Uuid>,
}

async fn materialize_skill_phases(
    tx: &mut Tx<'_>,
    run_id: Uuid,
    selected: &[Uuid],
    configured: &[SkillKind],
) -> Result<SkillPhaseMaterialization, AppError> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id,g.skill
         FROM learning_cycle_units u
         JOIN learning_skill_goals g ON g.unit_id=u.id
         WHERE u.id=ANY($1)",
    )
    .bind(selected)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let original: std::collections::HashMap<_, _> = selected
        .iter()
        .enumerate()
        .map(|(position, id)| (*id, position))
        .collect();
    let mut grouped: std::collections::BTreeMap<usize, Vec<(usize, Uuid)>> =
        std::collections::BTreeMap::new();
    for (id, skill) in rows {
        let Some(kind) = PhaseKind::parse(&skill) else {
            continue;
        };
        if let Some(&position) = original.get(&id) {
            grouped
                .entry(kind.index())
                .or_default()
                .push((position, id));
        }
    }
    let mut effective_configured = configured.to_vec();
    if effective_configured.is_empty() {
        effective_configured = grouped
            .keys()
            .filter_map(|index| match index {
                0 => Some(SkillKind::FollowAlong),
                1 => Some(SkillKind::SingleChoice),
                2 => Some(SkillKind::Spelling),
                3 => Some(SkillKind::MultiSelect),
                4 => Some(SkillKind::Translation),
                _ => None,
            })
            .collect();
    }
    let mut ordered_units = Vec::with_capacity(selected.len());
    let mut active_started = false;
    let mut has_questions = false;
    for (phase_index, kind) in canonical_phase_order(&effective_configured)
        .into_iter()
        .enumerate()
    {
        let mut units = grouped.remove(&kind.index()).unwrap_or_default();
        units.sort_unstable_by_key(|(position, _)| *position);
        let phase_id = Uuid::now_v7();
        let available = !units.is_empty();
        let state = if !available {
            "skipped"
        } else if !active_started {
            "active"
        } else {
            "pending"
        };
        if available {
            has_questions = true;
        }
        let started = available && !active_started;
        if started {
            active_started = true;
        }
        let kind_name = kind.name();
        let summary = (!available).then(|| {
            serde_json::json!({
                "total_count": 0,
                "answered_count": 0,
                "correct_count": 0,
                "skipped_count": 0,
                "accuracy": 0.0,
                "reason": "no_questions"
            })
        });
        sqlx::query(
            "INSERT INTO learning_run_phases(
                id,run_id,phase_index,kind,state,question_count,skipped_count,summary,started_at,completed_at
             ) VALUES($1,$2,$3,$4,$5,$6,$7,$8,
                      CASE WHEN $9 THEN clock_timestamp() END,
                      CASE WHEN $10 THEN clock_timestamp() END)",
        )
        .bind(phase_id)
        .bind(run_id)
        .bind(phase_index as i16)
        .bind(kind_name)
        .bind(state)
        .bind(units.len() as i32)
        .bind(0)
        .bind(summary)
        .bind(started)
        .bind(!available)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        ordered_units.extend(units.iter().map(|(_, id)| *id));
    }
    if !has_questions {
        return Err(conflict("本次没有可用的题型阶段"));
    }
    let first_active: i16 = sqlx::query_scalar(
        "SELECT phase_index FROM learning_run_phases WHERE run_id=$1 AND state='active' LIMIT 1",
    )
    .bind(run_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    sqlx::query("UPDATE learning_runs SET active_phase_index=$2 WHERE id=$1")
        .bind(run_id)
        .bind(first_active)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(SkillPhaseMaterialization { ordered_units })
}

async fn assign_skill_phases(tx: &mut Tx<'_>, run_id: Uuid) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE learning_questions q
         SET phase_id=p.id, phase_index=p.phase_index
         FROM learning_skill_goals g, learning_run_phases p
         WHERE q.run_id=$1 AND q.cycle_unit_id=g.unit_id
           AND p.run_id=$1
           AND p.kind=CASE g.skill
             WHEN 'spelling' THEN 'dictation'
             ELSE g.skill END",
    )
    .bind(run_id)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StartPage {
    Omit,
    Full,
    FirstWindow,
}

pub async fn start(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: StartLearningRun,
    ranking_enabled: bool,
) -> Result<LearningRun, AppError> {
    Ok(start_with_cache(
        pool,
        auth,
        id,
        input,
        ranking_enabled,
        None,
        StartPage::Omit,
    )
    .await?
    .run)
}

pub(super) async fn start_with_cache(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: StartLearningRun,
    ranking_enabled: bool,
    cache: Option<&super::preview_cache::PreviewCache>,
    page: StartPage,
) -> Result<StartLearningRunResponse, AppError> {
    let include_page = page != StartPage::Omit;
    let clock = std::time::Instant::now();
    let h = hash(&(id, &input))?;
    // Discover only the lock set first. Missing and foreign tasks get no
    // extra owners; the locked learner and receipt checks still precede 404.
    let mut connection = pool.acquire().await.map_err(AppError::internal)?;
    let acquired = clock.elapsed();
    let lists: Vec<Uuid> =
        sqlx::query_scalar("SELECT wordlist_ids FROM learning_tasks WHERE id=$1 AND user_id=$2")
            .bind(id)
            .bind(auth.subject)
            .fetch_optional(&mut *connection)
            .await
            .map_err(AppError::internal)?
            .unwrap_or_default();
    let discovered = clock.elapsed();
    let mut tx = begin_on(connection, auth, &lists).await?;
    let accounts_locked = clock.elapsed();
    if let Some(run) = service::start_receipt(&mut tx, auth, input.idempotency_key, &h).await? {
        tx.commit().await.map_err(AppError::internal)?;
        return service::get_run_with_page(pool, auth, run, include_page).await;
    }
    let t = task(&mut tx, auth, id).await?;
    let m = meta(&mut tx, id).await?;
    if m.generation_policy == "legacy_v1" {
        tx.commit().await.map_err(AppError::internal)?;
        let run = service::start(pool, auth, id, input).await?;
        return if include_page {
            service::get_run_with_page(pool, auth, run.id, true).await
        } else {
            Ok(StartLearningRunResponse {
                run,
                initial_questions: None,
            })
        };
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
    if skill {
        super::starter::ensure_startable(&mut tx, id).await?;
    }
    let mut recover = None;
    let mut remainder = None;
    if let Some(last) = last {
        let mut row = run(&mut tx, auth, last).await?;
        if (row.practice_mode.is_some() || multi) && row.state == LearningRunState::Active {
            let qs = questions(&mut tx, last).await?;
            let access = view_sources(&mut tx, auth, &lists, &row, &qs).await?;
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
        if skill {
            remainder =
                super::skills::replacement_budget(&mut tx, &row, row.state, c.id, day).await?;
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
    let locked = clock.elapsed();
    let mut scheduled = locked;
    let mut prepared_at = locked;
    let mut inserted = None;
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
        // Only the ordinary first mastery batch is eligible. Start from the
        // scheduler's real priority order, never from physical unit order.
        let ordinary = last.is_none()
            && m.generation_policy == mastery::MODE
            && m.follow_along_mode.is_none()
            && m.translation_mode.is_none()
            && matches!(
                t.question_type.as_deref(),
                // task() maps the default spelling type to NULL.
                None | Some(
                    choice_learning::CHOICE
                        | choice_learning::CHOICE_EN_TO_ZH
                        | "spelling_zh_to_en"
                )
            );
        let limit = t.daily_question_count.unwrap_or(20).min(20) as usize;
        // One extra row distinguishes a complete result from a truncated prefix.
        let priority = if ordinary {
            Some(mastery::eligible_prefix(&mut tx, c.id, day, Some((limit + 1) as i64)).await?)
        } else {
            None
        };
        let prefix = priority
            .as_deref()
            .filter(|ids| ids.len() > limit)
            .map(|ids| &ids[..limit]);
        let mut rows = super::units_subset(&mut tx, c.id, prefix).await?;
        let refs: Vec<_> = rows.iter().map(|u| &u.question).collect();
        // New questions retain eligibility, membership, and catalogue locks.
        // Replacements and skill generation need the full current documents.
        let compact = if let Some(cache) = cache.filter(|_| !multi && !skill && !adaptive) {
            if prefix.is_some()
                && c.total_count <= 1000
                && refs.iter().all(|q| q.entry_id.is_some())
            {
                let mut entries: Vec<_> = refs.iter().filter_map(|q| q.entry_id).collect();
                entries.sort_unstable();
                entries.dedup();
                BoardSources::load_entries(
                    &mut tx,
                    auth,
                    &lists,
                    &entries,
                    cache.fingerprints.clone(),
                )
                .await?
            } else {
                BoardSources::load(&mut tx, auth, &lists, &[c.id], cache.fingerprints.clone())
                    .await?
            }
        } else {
            None
        };
        let mut access = if let Some(sources) = compact {
            sources.for_start(&mut tx, &refs).await?
        } else {
            sources_for_units(&mut tx, auth, &lists, &refs).await?
        };
        // Duplicates, inaccessible sources and changed targets need the
        // complete candidate list so the next valid target can take the slot.
        let incomplete = prefix.is_some()
            && (rows.len() != limit
                || rows
                    .iter()
                    .any(|u| u.question.entry_id.is_none() || !access.can_practice(&u.question))
                || rows
                    .iter()
                    .map(|u| u.question.entry_id)
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    != limit);
        if incomplete {
            rows = units(&mut tx, c.id).await?;
            let refs = rows.iter().map(|u| &u.question).collect::<Vec<_>>();
            access = sources_for_units(&mut tx, auth, &lists, &refs).await?;
        }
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
            .filter(|u| {
                m.generation_policy != mastery::MODE
                    && u.covered_answer_id.is_none()
                    && access.can_practice(&u.question)
            })
            .collect();
        if pending.is_empty() && !skill && m.generation_policy != mastery::MODE {
            return Err(conflict("来源不可用，已保留本轮进度，请检查来源"));
        }
        let daily = t.task_type == LearningTaskType::Daily;
        let mut selected: Vec<Uuid> = if let Some(batch) = prefix.filter(|_| !incomplete) {
            batch.to_vec()
        } else if skill {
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
            let eligible = if let Some(ids) = priority.filter(|_| !incomplete) {
                ids
            } else if multi {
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
        scheduled = clock.elapsed();
        // The returned rows are final only if no post-insert rotation, list
        // choice generation or review shuffle can modify this batch.
        let direct = ordinary
            && rows
                .iter()
                .filter(|u| selected.contains(&u.question.id))
                .all(|u| {
                    let answer = &u.question.answer_snapshot;
                    u.covered_answer_id.is_none()
                        && u.question.custom_item_id.is_none()
                        && answer
                            .get("multi_select")
                            .is_none_or(serde_json::Value::is_null)
                        && answer
                            .pointer("/choice/strategy_version")
                            .and_then(|v| v.as_str())
                            != Some(crate::question_bank::list_choices::VERSION)
                });
        let choice_task = choice_learning::is_choice(t.question_type.as_deref());
        if choice_task {
            let spelling_units: std::collections::HashSet<Uuid> = if skill {
                sqlx::query_scalar(
                    "SELECT unit_id FROM learning_skill_goals
                     WHERE unit_id=ANY($1) AND skill='spelling'",
                )
                .bind(&selected)
                .fetch_all(&mut *tx)
                .await
                .map_err(AppError::internal)?
                .into_iter()
                .collect()
            } else {
                std::collections::HashSet::new()
            };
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
                    q.cycle_unit_id
                        .is_none_or(|unit_id| !spelling_units.contains(&unit_id))
                })
                .filter(|q| {
                    q.answer_snapshot.get("follow_along").is_none()
                        && q.answer_snapshot.get("translation").is_none()
                })
                .collect();
            let settings =
                serde_json::from_value(c.settings_snapshot.clone()).map_err(AppError::internal)?;
            let prepared = if let Some(cache) = cache.filter(|_| {
                last.is_none()
                    && matches!(
                        t.question_type.as_deref(),
                        Some(choice_learning::CHOICE_EN_TO_ZH | choice_learning::CHOICE)
                    )
                    && choice_learning::is_strict(m.choice_policy.as_deref())
            }) {
                cache
                    .first_batch(
                        &mut tx,
                        auth.subject,
                        c.id,
                        &settings,
                        &access,
                        &selected_units,
                    )
                    .await?
            } else {
                Vec::new()
            };
            choice_learning::materialize(
                &mut tx,
                &selected_units,
                (&prepared, cache.map(|c| c.fingerprints.as_ref())),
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
        prepared_at = clock.elapsed();
        let run_id = Uuid::now_v7();
        let expires = daily.then(|| t.ends_at.map_or(window_end, |e| e.min(window_end)));
        let issued:RunRow=sqlx::query_as("INSERT INTO learning_runs(id,task_id,user_id,task_revision,task_type,business_day,window_start,window_end,expires_at,settings_snapshot,seed,target_count,state,generation_version,grading_version,cycle_id,question_type,practice_mode) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,'active',$13,$14,$15,$16,$17) RETURNING *")
  .bind(run_id).bind(id).bind(auth.subject).bind(t.revision).bind(t.task_type).bind(daily.then_some(day)).bind(daily.then_some(window_start)).bind(daily.then_some(window_end)).bind(expires).bind(&c.settings_snapshot).bind(Uuid::now_v7()).bind(selected.len() as i32).bind(&c.generation_version).bind(if c.generation_version == WORDLIST_GENERATION_VERSION && choice_task {WORDLIST_GRADING_VERSION} else {&c.grading_version}).bind(c.id).bind(t.question_type.as_deref().unwrap_or("spelling_zh_to_en")).bind((skill || adaptive || m.generation_policy==mastery::MODE).then_some(&m.generation_policy)).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
        if skill {
            let configured = m
                .skill_text_config
                .as_ref()
                .map(|config| config.question_types.as_slice())
                .unwrap_or(&[]);
            selected = materialize_skill_phases(&mut tx, run_id, &selected, configured)
                .await?
                .ordered_units;
        }
        if direct {
            let sql = concat!(
                include_str!("insert_questions.sql"),
                " RETURNING id,position,source_wordlist_id,source_membership_id,source_public_generation,entry_id,entry_archive_generation,publication_id,pos_id,sense_id,prompt_snapshot,answer_snapshot,cycle_unit_id,practice_kind,phase_id,phase_index,custom_item_id,translation_progress,false AS spelling_hint_seen,NULL::text AS adaptive_result,false AS feedback_pending"
            );
            let mut questions: Vec<QuestionRow> = sqlx::query_as(sql)
                .bind(run_id)
                .bind(&selected)
                .fetch_all(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            if questions.len() != selected.len() {
                return Err(unavailable());
            }
            questions.sort_unstable_by_key(|q| q.position);
            inserted = Some((issued, questions));
        } else {
            sqlx::query(include_str!("insert_questions.sql"))
                .bind(run_id)
                .bind(&selected)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        }
        if skill {
            assign_skill_phases(&mut tx, run_id).await?;
        }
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
        if choice_task && !direct {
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
            translation::rotate_skill_examples(&mut tx, run_id).await?;
            super::skills::freeze_slots(&mut tx, run_id, c.id, &access).await?;
        }
        if !direct && choice_task && (skill || m.generation_policy == mastery::MODE) {
            shuffle_review_choices(&mut tx, id, run_id).await?;
        }
        run_id
    };
    let written = clock.elapsed();
    let fresh = inserted.is_some();
    let (row, qs) = match inserted {
        Some(pair) => pair,
        None => (
            run(&mut tx, auth, run_id).await?,
            questions(&mut tx, run_id).await?,
        ),
    };
    let access = if let Some(cache) = cache {
        board_run_sources(&mut tx, auth, &lists, &row, &qs, Some(&cache.fingerprints)).await?
    } else {
        view_sources(&mut tx, auth, &lists, &row, &qs).await?
    };
    let ans = if fresh {
        Default::default()
    } else {
        answers(&mut tx, run_id).await?
    };
    if row.state == LearningRunState::Active && !has_answerable_question(&qs, &ans, &access) {
        return Err(unavailable());
    }
    service::save_start(&mut tx, auth, id, run_id, &input, h).await?;
    let checked = clock.elapsed();
    let view = if fresh {
        summarize_new_run(&mut tx, &row, &qs, &access).await?
    } else {
        run_view(&mut tx, &row, &qs, &access).await?
    };
    let initial_questions = if include_page {
        // This is a real first page over an already-issued batch. Never
        // truncate a recovered run: the first unanswered item may be later.
        let short = page == StartPage::FirstWindow
            && fresh
            && qs.len() > 2
            && view.state == LearningRunState::Active
            && access.practice_run.is_none()
            && (t.question_type.is_none()
                || choice_learning::is_strict(m.choice_policy.as_deref()));
        let page_size = if short { 2 } else { 50 };
        Some(service::question_page(&mut tx, &row, &qs, &access, &ans, (1, page_size)).await?)
    } else {
        None
    };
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
    let rendered = clock.elapsed();
    tx.commit().await.map_err(AppError::internal)?;
    tracing::info!(
        event = "plan_start_phases",
        fresh,
        acquire_us = acquired.as_micros() as u64,
        account_us = (accounts_locked - discovered).as_micros() as u64,
        lock_us = locked.as_micros() as u64,
        schedule_us = (scheduled - locked).as_micros() as u64,
        draw_us = (prepared_at - scheduled).as_micros() as u64,
        write_us = (written - prepared_at).as_micros() as u64,
        check_us = (checked - written).as_micros() as u64,
        view_us = (rendered - checked).as_micros() as u64,
        commit_us = (clock.elapsed() - rendered).as_micros() as u64
    );
    Ok(StartLearningRunResponse {
        run: view,
        initial_questions,
    })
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
