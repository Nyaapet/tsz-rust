//! Task lifecycle and legacy runs. Answer transactions are owned by `answers`.
pub(super) mod answers;
pub use answers::answer;

use super::{dto::*, plans::dto::StartLearningRunResponse, question::*, repository::*};
use crate::{
    api::page_meta,
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    learning_tasks::rewards,
    platform::hash_json as hash,
};
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;
pub(super) fn validate(
    kind: LearningTaskType,
    ids: &[Uuid],
    n: Option<i32>,
    ends: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<(), AppError> {
    if ids.is_empty() || ids.len() > 5 || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(invalid("请选择 1–5 个不重复词表"));
    }
    if (kind == LearningTaskType::Daily && !n.is_some_and(|n| (1..=200).contains(&n)))
        || (kind == LearningTaskType::Longterm && (n.is_some() || ends.is_some()))
    {
        return Err(invalid("每日题量须为 1–200；长期任务不设每日题量和截止"));
    }
    Ok(())
}
fn name(value: &str) -> Result<(), AppError> {
    if value.trim().is_empty() || value.chars().count() > 100 {
        return Err(invalid("名称须为 1–100 字"));
    }
    Ok(())
}
pub(super) fn match_hash(old: &[u8], new: &[u8]) -> Result<(), AppError> {
    if old != new {
        return Err(AppError::conflict(
            ErrorCode::IdempotencyConflict,
            None,
            "请求键已用于不同内容",
        ));
    }
    Ok(())
}
pub(super) async fn create_receipt(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    key: Uuid,
    h: &[u8],
) -> Result<Option<Uuid>, AppError> {
    let old: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id,create_hash FROM learning_tasks WHERE user_id=$1 AND create_key=$2 UNION ALL SELECT task_id,request_hash FROM learning_plan_reuse_receipts WHERE user_id=$1 AND request_key=$2 LIMIT 1",
    )
    .bind(auth.subject)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if let Some((id, old)) = old {
        match_hash(&old, h)?;
        Ok(Some(id))
    } else {
        Ok(None)
    }
}
pub(super) async fn legacy_pool(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    ids: &[Uuid],
    level: Option<&str>,
) -> Result<(CandidatePool, i64, LearningContext), AppError> {
    pool_for_policy(tx, auth, ids, level, None, Default::default()).await
}
pub(super) async fn plan_sources(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    ids: &[Uuid],
) -> Result<(LearningContext, SourceAccess, i64), AppError> {
    let context = learner(tx, auth).await?;
    let access = sources(tx, auth, ids).await?;
    if access.lists.len() != ids.len() {
        return Err(unavailable());
    }
    let entries: HashSet<_> = access.ordered.iter().map(|(_, e)| e).collect();
    if entries.len() > 1000 {
        return Err(invalid("来源超过 1000 个词条，请拆分任务"));
    }
    let count = entries.len() as i64;
    Ok((context, access, count))
}

pub(super) async fn pool_for_policy(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    ids: &[Uuid],
    level: Option<&str>,
    plan: Option<&super::plans::dto::PreviewLearningPlan>,
    extra: super::plans::dto::ExtraQuestions,
) -> Result<(CandidatePool, i64, LearningContext), AppError> {
    let (mut context, access, entry_count) = plan_sources(tx, auth, ids).await?;
    if let Some(level) = level {
        context.cefr_level = level.to_owned();
    }
    let policy = plan.and_then(|p| p.choice_policy.as_deref());
    let question_type = plan.and_then(|p| p.question_type.as_deref());
    let wordlist = plan.is_some();
    let candidates = if extra.follow_along.is_some() || extra.translation.is_some() {
        super::plans::mixed_questions::pool(tx, &access, &context, question_type, policy, extra)
            .await?
    } else {
        candidates_for_sources(
            tx,
            &access,
            &context,
            question_type,
            wordlist,
            policy,
            extra,
        )
        .await?
    };
    if candidates.candidates.len() > 2000 {
        return Err(invalid("候选超过 2000 题，请拆分任务"));
    }
    Ok((candidates, entry_count, context))
}
pub(super) async fn candidates_for_sources(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    question_type: Option<&str>,
    wordlist: bool,
    policy: Option<&str>,
    extra: super::plans::dto::ExtraQuestions,
) -> Result<CandidatePool, AppError> {
    let entries: HashSet<_> = access.ordered.iter().map(|(_, e)| e).collect();
    let unavailable_entries = entries
        .iter()
        .filter(|e| access.new_learning_publication(e).is_none())
        .count() as i64;
    use super::plans::{dto::PracticeQuestionType as Kind, readiness::TypeSupply};
    use crate::question_bank::learning as choice;
    if matches!(
        question_type,
        Some(choice::MULTI_SELECT | choice::FORM_SPELLING)
    ) {
        let multiple = question_type == Some(choice::MULTI_SELECT);
        let mut result =
            structured_candidates(tx, access, context, multiple, policy, extra, None).await?;
        result.exclusions.unavailable_entries = unavailable_entries;
        if multiple && !choice::multi_allows_spelling(policy) {
            strict_choice_preview(&mut result, access, context)?;
        }
        return Ok(result);
    }
    let choice = crate::question_bank::learning::is_choice(question_type);
    let mut candidates = if choice {
        crate::question_bank::learning::build_pool(
            tx,
            &access.learning_sources(&context.english_variant)?,
            context,
            policy.is_some(),
            question_type == Some(crate::question_bank::learning::CHOICE_EN_TO_ZH),
            Some(extra.prepare_multiselect_review),
            None,
        )
        .await?
    } else if wordlist {
        build_wordlist_candidates(&access.learning_sources(&context.english_variant)?, context)?
    } else {
        build_candidates(&access.learning_sources(&context.english_variant)?, context)?
    };
    candidates.exclusions.unavailable_entries = unavailable_entries;
    if crate::question_bank::learning::is_strict(policy) {
        strict_choice_preview(&mut candidates, access, context)?;
        return Ok(candidates);
    }
    let mut spelling_count = if choice {
        0
    } else {
        candidates.candidates.len()
    };
    if wordlist && choice {
        let mut spelling = build_wordlist_candidates(
            &access.learning_sources(&context.english_variant)?,
            context,
        )?;
        spelling_count = spelling.candidates.len();
        spelling.candidates.retain(|candidate| {
            !candidates
                .candidates
                .iter()
                .any(|c| c.unit_key == candidate.unit_key)
        });
        candidates.candidates.extend(spelling.candidates);
        candidates.exclusions = spelling.exclusions;
        candidates.exclusions.unavailable_entries = unavailable_entries;
    }
    if wordlist {
        for source in &access.custom {
            if let Some((revision, generation)) = access.lists.get(&source.wordlist_id) {
                match custom_candidate(source, *revision, *generation) {
                    Ok(candidate) => {
                        spelling_count += 1;
                        candidates.candidates.push(candidate);
                    }
                    Err(reason) => reason.record(&mut candidates.exclusions),
                }
            }
        }
    }
    candidates
        .practice_supply
        .insert(Kind::Spelling, TypeSupply::counted(spelling_count));
    Ok(candidates)
}

pub(super) fn structured_custom(access: &SourceAccess) -> Vec<Candidate> {
    access
        .custom
        .iter()
        .filter_map(|source| {
            let (revision, generation) = access.lists.get(&source.wordlist_id)?;
            custom_candidate(source, *revision, *generation).ok()
        })
        .collect()
}

pub(super) async fn structured_candidates(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    multiple: bool,
    policy: Option<&str>,
    extra: super::plans::dto::ExtraQuestions,
    targets: Option<&HashSet<LearningTarget>>,
) -> Result<CandidatePool, AppError> {
    use crate::question_bank::learning as choice;
    let sources = access.learning_sources(&context.english_variant)?;
    let spelling = !multiple || choice::multi_allows_spelling(policy);
    let custom = structured_custom(access);
    let mut result = structured::configured_pool(
        tx,
        &sources,
        context,
        &custom,
        structured::PoolOptions {
            spelling,
            multiple,
            prepare: extra.prepare_multiselect_review && access.practice_run.is_none(),
            strict_private: access.practice_run.is_some()
                && policy == Some(choice::STRICT_POLICY)
                && multiple
                && extra.follow_along.is_none()
                && extra.translation.is_none(),
        },
        targets,
        None,
    )
    .await?;
    if multiple && choice::multi_allows_single(policy) {
        let mut missing = targets.cloned();
        if let Some(missing) = &mut missing {
            for key in result.candidates.iter().filter_map(Candidate::target) {
                missing.remove(&key);
            }
            if missing.is_empty() {
                return Ok(result);
            }
        }
        let singles = choice::build_pool(
            tx,
            &sources,
            context,
            true,
            true,
            Some(extra.prepare_multiselect_review),
            missing.as_ref(),
        )
        .await?;
        result.practice_supply.extend(singles.practice_supply);
        let mut singles: std::collections::BTreeMap<_, _> = singles
            .candidates
            .into_iter()
            .map(|c| (c.unit_key.clone(), c))
            .collect();
        for candidate in &mut result.candidates {
            if let Some(single) = singles.remove(&candidate.unit_key)
                && candidate.answer.multi_select.is_none()
            {
                candidate.answer.choice = single.answer.choice;
            }
        }
        // A single choice can be viable even when independent spelling is ambiguous.
        result.candidates.extend(singles.into_values());
    }
    Ok(result)
}

pub(super) fn strict_choice_preview(
    pool: &mut CandidatePool,
    access: &SourceAccess,
    context: &LearningContext,
) -> Result<(), AppError> {
    use super::plans::dto::{
        ChoicePlanPreview, ChoiceUnavailableItem, ChoiceUnavailableReason as Reason,
    };
    let mut base =
        build_wordlist_candidates(&access.learning_sources(&context.english_variant)?, context)?;
    for source in &access.custom {
        if let Some((revision, generation)) = access.lists.get(&source.wordlist_id) {
            match custom_candidate(source, *revision, *generation) {
                Ok(candidate) => base.candidates.push(candidate),
                Err(reason) => reason.record(&mut base.exclusions),
            }
        }
    }
    let selected: HashSet<_> = pool
        .candidates
        .iter()
        .map(|c| c.unit_key.as_str())
        .collect();
    let mut unavailable = Vec::new();
    for c in base
        .candidates
        .iter()
        .filter(|c| !selected.contains(c.unit_key.as_str()))
    {
        let reason = if c.custom_item_id.is_some() {
            Reason::CustomSourceUnsupported
        } else {
            match pool.choice_failures.get(&c.unit_key).map(String::as_str) {
                Some("unselected_meaning") => continue,
                Some("missing_structure") => Reason::MissingStructure,
                Some("insufficient_correct_options") => Reason::InsufficientCorrectOptions,
                Some("overlapping_correct_options") => Reason::OverlappingCorrectOptions,
                Some("preparing_distractors") => Reason::PreparingDistractors,
                Some("evidence_incomplete") => Reason::EvidenceIncomplete,
                Some("target_unaligned") => Reason::TargetUnaligned,
                Some("insufficient_distractors") => Reason::InsufficientDistractors,
                _ => Reason::TargetIneligible,
            }
        };
        unavailable.push(ChoiceUnavailableItem {
            unit_key: c.unit_key.clone(),
            source_wordlist_id: c.source_wordlist_id,
            entry_id: c.entry_id,
            item_id: c.custom_item_id,
            spelling: c.answer.answers.first().cloned().unwrap_or_default(),
            definition: c.prompt.definition.clone(),
            reason,
        });
    }
    let count = unavailable.len();
    unavailable.truncate(100);
    let unavailable_entries = pool.exclusions.unavailable_entries;
    pool.exclusions = base.exclusions;
    pool.exclusions.unavailable_entries = unavailable_entries;
    pool.choice_preview = Some(ChoicePlanPreview {
        total_count: (selected.len() + count) as i64,
        unavailable_count: count as i64,
        unavailable_truncated: count > 100,
        unavailable_items: unavailable,
    });
    Ok(())
}

pub async fn preview(
    pool: &PgPool,
    auth: &AuthUser,
    input: PreviewLearningTask,
) -> Result<LearningPreview, AppError> {
    validate(
        input.task_type,
        &input.wordlist_ids,
        input.daily_question_count,
        input.ends_at,
    )?;
    let mut tx = begin(pool, auth, &input.wordlist_ids).await?;
    let (candidates, entry_count, settings) =
        legacy_pool(&mut tx, auth, &input.wordlist_ids, None).await?;
    let eligible_count = candidates.candidates.len() as i64;
    let at = now(&mut tx).await?;
    let can_start = eligible_count >= i64::from(input.daily_question_count.unwrap_or(1))
        && input.ends_at.is_none_or(|t| t > at);
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(LearningPreview {
        eligible_count,
        entry_count,
        settings,
        exclusions: candidates.exclusions,
        can_start,
    })
}
pub async fn create(
    pool: &PgPool,
    auth: &AuthUser,
    input: CreateLearningTask,
) -> Result<LearningTask, AppError> {
    name(&input.name)?;
    validate(
        input.task_type,
        &input.wordlist_ids,
        input.daily_question_count,
        input.ends_at,
    )?;
    let h = hash(&input)?;
    // No source dependency for a committed creation receipt.
    let mut receipt = begin(pool, auth, &[]).await?;
    if let Some(id) = create_receipt(&mut receipt, auth, input.idempotency_key, &h).await? {
        let result = task(&mut receipt, auth, id).await?;
        receipt.commit().await.map_err(AppError::internal)?;
        return Ok(result);
    }
    receipt.commit().await.map_err(AppError::internal)?;
    let mut tx = begin(pool, auth, &input.wordlist_ids).await?;
    let id = if let Some(id) = create_receipt(&mut tx, auth, input.idempotency_key, &h).await? {
        id
    } else {
        let at = now(&mut tx).await?;
        if input.ends_at.is_some_and(|t| t <= at) {
            return Err(invalid("结束时间必须晚于当前时间"));
        }
        let access = sources(&mut tx, auth, &input.wordlist_ids).await?;
        if access.lists.len() != input.wordlist_ids.len() {
            return Err(unavailable());
        }
        let id = Uuid::now_v7();
        if input.task_type == LearningTaskType::Daily && access.practice_run.is_none() {
            crate::check_ins::ensure_supply(&mut tx, &input.wordlist_ids).await?;
        }
        sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,daily_question_count,ends_at,create_key,create_hash,legacy_supply_ready,settings_snapshot)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,true,$10)")
            .bind(id).bind(auth.subject).bind(input.name.trim()).bind(input.task_type)
            .bind(&input.wordlist_ids).bind(input.daily_question_count).bind(input.ends_at)
            .bind(input.idempotency_key).bind(h).bind(serde_json::to_value(learner(&mut tx, auth).await?).map_err(AppError::internal)?).execute(&mut *tx)
            .await.map_err(AppError::internal)?;
        id
    };
    let result = task(&mut tx, auth, id).await?;
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}
pub async fn rename(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: RenameLearningTask,
) -> Result<LearningTask, AppError> {
    name(&input.name)?;
    let mut tx = begin(pool, auth, &[]).await?;
    let t = task(&mut tx, auth, id).await?;
    if t.revision != input.expected_revision {
        return Err(conflict("任务版本已变化"));
    }
    sqlx::query("UPDATE learning_tasks SET name=$2,revision=revision+1 WHERE id=$1")
        .bind(id)
        .bind(input.name.trim())
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let result = task(&mut tx, auth, id).await?;
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}
pub async fn archive(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: ArchiveLearningTask,
) -> Result<LearningTask, AppError> {
    let mut tx = begin(pool, auth, &[]).await?;
    let t = task(&mut tx, auth, id).await?;
    if t.revision != input.expected_revision {
        return Err(conflict("任务版本已变化"));
    }
    sqlx::query("UPDATE learning_tasks SET state='archived',revision=revision+1 WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query("UPDATE learning_runs SET state='cancelled' WHERE task_id=$1 AND state='active'")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    super::plans::cancel_cycles(&mut tx, id).await?;
    let result = task(&mut tx, auth, id).await?;
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}
pub(super) async fn start_receipt(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    key: Uuid,
    h: &[u8],
) -> Result<Option<Uuid>, AppError> {
    let row:Option<(Uuid,Vec<u8>)>=sqlx::query_as("SELECT run_id,request_hash FROM learning_run_start_requests WHERE user_id=$1 AND request_key=$2").bind(auth.subject).bind(key).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    if let Some((id, old)) = row {
        match_hash(&old, h)?;
        Ok(Some(id))
    } else {
        Ok(None)
    }
}
pub(super) async fn save_start(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    task_id: Uuid,
    id: Uuid,
    input: &StartLearningRun,
    h: Vec<u8>,
) -> Result<(), AppError> {
    sqlx::query("INSERT INTO learning_run_start_requests(user_id,request_key,task_id,request_hash,run_id) VALUES($1,$2,$3,$4,$5)").bind(auth.subject).bind(input.idempotency_key).bind(task_id).bind(h).bind(id).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}
pub(crate) fn insufficient_questions(available: usize, required: i32) -> AppError {
    AppError::conflict(
        ErrorCode::LearningInsufficientQuestions,
        None,
        format!("仅有 {available} 道可出题内容，需要 {required} 道；请查看预览排除原因"),
    )
    .with_detail_template(
        crate::i18n::errors::DetailTemplate::LearningInsufficientQuestions {
            available,
            required,
        },
    )
}

pub async fn start(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: StartLearningRun,
) -> Result<LearningRun, AppError> {
    let h = hash(&(id, &input))?;
    let mut receipt = begin(pool, auth, &[]).await?;
    let prior = start_receipt(&mut receipt, auth, input.idempotency_key, &h).await?;
    receipt.commit().await.map_err(AppError::internal)?;
    if let Some(run) = prior {
        return get_run(pool, auth, run).await;
    }
    let lists = task_lists(pool, auth, id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    let t = task(&mut tx, auth, id).await?;
    if let Some(run) = start_receipt(&mut tx, auth, input.idempotency_key, &h).await? {
        tx.commit().await.map_err(AppError::internal)?;
        return get_run(pool, auth, run).await;
    }
    if t.revision != input.expected_revision {
        return Err(conflict("任务版本已变化"));
    }
    let at = now(&mut tx).await?;
    if t.state != LearningTaskState::Active || t.ends_at.is_some_and(|e| e <= at) {
        return Err(unavailable());
    }
    let (day, window_start, window_end) = business_window(at);
    let latest: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM learning_runs WHERE task_id=$1 ORDER BY started_at DESC,id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let mut recover = None;
    if let Some(last) = latest {
        let row = run(&mut tx, auth, last).await?;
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
        }
        let same_day = t.task_type == LearningTaskType::Longterm || row.business_day == Some(day);
        if same_day
            && (view.state == LearningRunState::Active
                || (t.task_type == LearningTaskType::Daily
                    && view.state == LearningRunState::Completed))
        {
            recover = Some(last);
        } else if (same_day || input.after_run_id.is_some()) && input.after_run_id != Some(last) {
            tx.commit().await.map_err(AppError::internal)?;
            return Err(conflict("请明确选择从最新轮次重新开始"));
        }
        if recover.is_some() && input.after_run_id.is_some() && input.after_run_id != Some(last) {
            return Err(conflict("已有后继轮次，请恢复当前进度"));
        }
    } else if input.after_run_id.is_some() {
        return Err(conflict("前驱轮次不存在"));
    }
    let run_id = if let Some(run) = recover {
        run
    } else {
        let level: Option<String> = sqlx::query_scalar(
            "SELECT settings_snapshot->>'cefr_level' FROM learning_tasks WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let (mut candidates, _, settings) =
            match legacy_pool(&mut tx, auth, &lists, level.as_deref()).await {
                Ok(result) => result,
                Err(error) => {
                    tx.commit().await.map_err(AppError::internal)?;
                    return Err(error);
                }
            };
        let count = t
            .daily_question_count
            .unwrap_or(candidates.candidates.len() as i32);
        if count == 0 || candidates.candidates.len() < (count as usize) {
            tx.commit().await.map_err(AppError::internal)?;
            return Err(insufficient_questions(candidates.candidates.len(), count));
        }
        let seed = Uuid::now_v7();
        if t.task_type == LearningTaskType::Daily {
            candidates.candidates.sort_by_cached_key(|c| {
                hash(&(seed, &c.unit_key)).expect("serializable candidate key")
            });
        }
        let run = Uuid::now_v7();
        let daily = t.task_type == LearningTaskType::Daily;
        let expires = if daily {
            Some(t.ends_at.map_or(window_end, |e| e.min(window_end)))
        } else {
            None
        };
        sqlx::query("INSERT INTO learning_runs(id,task_id,user_id,task_revision,task_type,business_day,window_start,window_end,expires_at,settings_snapshot,seed,target_count,state,generation_version,grading_version) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,'active',$13,$14)").bind(run).bind(id).bind(auth.subject).bind(t.revision).bind(t.task_type).bind(daily.then_some(day)).bind(daily.then_some(window_start)).bind(daily.then_some(window_end)).bind(expires).bind(serde_json::to_value(settings).map_err(AppError::internal)?).bind(seed).bind(count).bind(GENERATION_VERSION).bind(GRADING_VERSION).execute(&mut *tx).await.map_err(AppError::internal)?;
        for (position, c) in candidates
            .candidates
            .into_iter()
            .take(count as usize)
            .enumerate()
        {
            sqlx::query("INSERT INTO learning_questions(id,run_id,position,source_wordlist_id,source_revision,entry_id,entry_archive_generation,publication_id,pos_id,sense_id,definition_id,form_ids,unit_key,prompt_snapshot,answer_snapshot,fingerprint,source_membership_id,source_public_generation) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)").bind(Uuid::now_v7()).bind(run).bind(position as i32).bind(c.source_wordlist_id).bind(c.source_revision).bind(c.entry_id).bind(c.entry_archive_generation).bind(c.publication_id).bind(c.pos_id).bind(c.sense_id).bind(c.definition_id).bind(&c.form_ids).bind(&c.unit_key).bind(serde_json::to_value(&c.prompt).map_err(AppError::internal)?).bind(serde_json::to_value(&c.answer).map_err(AppError::internal)?).bind(hash(&c)?).bind(c.source_membership_id).bind(c.source_public_generation).execute(&mut *tx).await.map_err(AppError::internal)?;
        }
        let time = now(&mut tx).await?;
        if expires.is_some_and(|e| e <= time) {
            return Err(unavailable());
        }
        run
    };
    save_start(&mut tx, auth, id, run_id, &input, h).await?;
    let final_run = run(&mut tx, auth, run_id).await?;
    let fixed = questions(&mut tx, run_id).await?;
    let final_access = sources_for_questions(&mut tx, auth, &lists, &final_run, &fixed).await?;
    if final_run.state == LearningRunState::Active
        && fixed.iter().any(|q| !final_access.available(q))
    {
        return Err(unavailable());
    }
    learner(&mut tx, auth).await?;
    let time = now(&mut tx).await?;
    if final_run.state == LearningRunState::Active
        && final_run.expires_at.is_some_and(|e| e <= time)
    {
        return Err(unavailable());
    }
    tx.commit().await.map_err(AppError::internal)?;
    get_run(pool, auth, run_id).await
}
pub async fn get_run(pool: &PgPool, auth: &AuthUser, id: Uuid) -> Result<LearningRun, AppError> {
    Ok(get_run_with_page(pool, auth, id, false).await?.run)
}

pub async fn continue_phase(
    pool: &PgPool,
    auth: &AuthUser,
    run_id: Uuid,
    phase_id: Uuid,
    invitation_rewards_enabled: bool,
) -> Result<LearningRun, AppError> {
    let task_id = run_task(pool, auth, run_id).await?;
    let lists = task_lists(pool, auth, task_id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    task(&mut tx, auth, task_id).await?;
    let row = run(&mut tx, auth, run_id).await?;
    if row.practice_mode.as_deref() != Some(super::skills::MODE) {
        return Err(conflict("当前练习不包含阶段总结"));
    }
    let phase: PhaseRow = sqlx::query_as(
        "SELECT id,phase_index,kind,state,question_count,answered_count,correct_count,
                skipped_count,summary,started_at,completed_at
         FROM learning_run_phases WHERE id=$1 AND run_id=$2 FOR UPDATE",
    )
    .bind(phase_id)
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("阶段不存在"))?;
    if phase.state == "completed" {
        let qs = questions(&mut tx, run_id).await?;
        let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
        let view = run_view(&mut tx, &row, &qs, &access).await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(view);
    }
    if row.phase_state != "awaiting_summary" || phase.state != "awaiting_summary" {
        if phase.state == "active" && row.phase_state == "active" {
            let qs = questions(&mut tx, run_id).await?;
            let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
            let view = run_view(&mut tx, &row, &qs, &access).await?;
            tx.commit().await.map_err(AppError::internal)?;
            return Ok(view);
        }
        return Err(conflict("当前阶段还没有完成"));
    }
    let next: Option<PhaseRow> = sqlx::query_as(
        "SELECT id,phase_index,kind,state,question_count,answered_count,correct_count,
                skipped_count,summary,started_at,completed_at
         FROM learning_run_phases
         WHERE run_id=$1 AND state='pending'
         ORDER BY phase_index LIMIT 1 FOR UPDATE",
    )
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let at = now(&mut tx).await?;
    if let Some(next) = next {
        sqlx::query("UPDATE learning_run_phases SET state='completed',completed_at=$2 WHERE id=$1")
            .bind(phase_id)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        sqlx::query("UPDATE learning_run_phases SET state='active',started_at=$2 WHERE id=$1")
            .bind(next.id)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        sqlx::query(
            "UPDATE learning_runs SET active_phase_index=$2,phase_state='active' WHERE id=$1",
        )
        .bind(run_id)
        .bind(next.phase_index)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    } else {
        let (answered, correct_count): (i64, i64) = sqlx::query_as(
            "SELECT count(*),count(*) FILTER(WHERE is_correct) FROM learning_answers WHERE run_id=$1",
        )
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let completion_id = Uuid::now_v7();
        sqlx::query("INSERT INTO learning_completions(id,run_id,task_id,user_id,task_type,business_day,task_revision,target_count,answered_count,correct_count,completed_at,generation_version,grading_version,question_type) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
            .bind(completion_id).bind(run_id).bind(task_id).bind(auth.subject).bind(row.task_type)
            .bind(row.business_day).bind(row.task_revision).bind(row.target_count)
            .bind(answered as i32).bind(correct_count as i32).bind(at)
            .bind(&row.generation_version).bind(&row.grading_version).bind(&row.question_type)
            .execute(&mut *tx).await.map_err(AppError::internal)?;
        sqlx::query("UPDATE learning_run_phases SET state='completed',completed_at=$2 WHERE id=$1")
            .bind(phase_id)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        sqlx::query(
            "UPDATE learning_runs SET state='completed',phase_state='completed' WHERE id=$1",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let qs = questions(&mut tx, run_id).await?;
        let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
        if access.practice_run.is_none() {
            rewards::settle_completion_in(&mut tx, completion_id).await?;
            crate::invitations::service::settle_qualified_in(
                &mut tx,
                completion_id,
                auth.subject,
                invitation_rewards_enabled,
            )
            .await?;
        }
    }
    let row = run(&mut tx, auth, run_id).await?;
    let qs = questions(&mut tx, run_id).await?;
    let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
    let view = run_view(&mut tx, &row, &qs, &access).await?;
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(view)
}

pub(super) async fn get_run_with_page(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    include_page: bool,
) -> Result<StartLearningRunResponse, AppError> {
    let task_id = run_task(pool, auth, id).await?;
    let lists = task_lists(pool, auth, task_id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    task(&mut tx, auth, task_id).await?;
    let row = run(&mut tx, auth, id).await?;
    let qs = questions(&mut tx, id).await?;
    let access = view_sources(&mut tx, auth, &lists, &row, &qs).await?;
    let run = run_view(&mut tx, &row, &qs, &access).await?;
    let initial_questions = if include_page {
        let ans = answers(&mut tx, id).await?;
        Some(question_page(&mut tx, &row, &qs, &access, &ans, (1, 50)).await?)
    } else {
        None
    };
    let result = StartLearningRunResponse {
        run,
        initial_questions,
    };
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}
pub async fn get_questions(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    query: LearningPageQuery,
    include_run: bool,
) -> Result<LearningQuestionPageResponse, AppError> {
    get_questions_with_cache(pool, auth, id, query, include_run, None).await
}

pub(super) async fn get_questions_with_cache(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    query: LearningPageQuery,
    include_run: bool,
    cache: Option<&BoardFingerprints>,
) -> Result<LearningQuestionPageResponse, AppError> {
    let (p, s) = page(&query)?;
    let (task_id, lists) = run_scope(pool, auth, id)
        .await?
        .ok_or_else(|| AppError::not_found("轮次不存在"))?;
    let mut tx = begin(pool, auth, &lists).await?;
    task(&mut tx, auth, task_id).await?;
    let row = run(&mut tx, auth, id).await?;
    let qs = questions(&mut tx, id).await?;
    let access = progress_sources(&mut tx, auth, &lists, &row, &qs, cache).await?;
    let ans = answers(&mut tx, id).await?;
    let LearningQuestionPage { items, pagination } =
        question_page(&mut tx, &row, &qs, &access, &ans, (p, s)).await?;
    let current_run = if include_run {
        Some(run_view(&mut tx, &row, &qs, &access).await?)
    } else {
        None
    };
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(LearningQuestionPageResponse {
        items,
        pagination,
        current_run,
    })
}

pub(super) async fn question_page(
    tx: &mut Tx<'_>,
    row: &RunRow,
    qs: &[QuestionRow],
    access: &SourceAccess,
    ans: &std::collections::HashMap<Uuid, AnswerRow>,
    (p, s): (u32, u32),
) -> Result<LearningQuestionPage, AppError> {
    let visible: Vec<&QuestionRow> = if row.practice_mode.as_deref() == Some(super::skills::MODE) {
        if row.phase_state == "active" {
            qs.iter()
                .filter(|q| q.phase_index == Some(row.active_phase_index))
                .collect()
        } else {
            Vec::new()
        }
    } else {
        qs.iter().collect()
    };
    let total = visible.len() as i64;
    let page = visible
        .into_iter()
        .skip((u64::from(p - 1) * u64::from(s)) as usize)
        .take(s as usize);
    let mut items = page
        .clone()
        .map(|q| question_view(q, ans.get(&q.id), access, &row.question_type))
        .collect::<Result<Vec<_>, _>>()?;
    super::presentation::populate(tx, page, &mut items).await?;
    if row.practice_mode.as_deref() == Some(super::skills::MODE) {
        super::skills::groups(tx, row, &mut items).await?;
    }
    Ok(LearningQuestionPage {
        items,
        pagination: page_meta(p, s, total),
    })
}
pub async fn detail(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
) -> Result<LearningTaskDetail, AppError> {
    let mut tx = begin(pool, auth, &[]).await?;
    let t = task(&mut tx, auth, id).await?;
    let at = now(&mut tx).await?;
    let day = business_window(at).0;
    let current:Option<Uuid>=sqlx::query_scalar("SELECT id FROM learning_runs WHERE task_id=$1 AND ($2='longterm' OR business_day=$3) ORDER BY started_at DESC,id DESC LIMIT 1").bind(id).bind(t.task_type).bind(day).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    let current_run = match current {
        Some(id) => Some(get_run(pool, auth, id).await?),
        None => None,
    };
    Ok(LearningTaskDetail {
        task: t,
        server_time: at,
        business_day: day,
        timezone: "Asia/Shanghai".into(),
        current_run,
    })
}
pub async fn list(
    pool: &PgPool,
    auth: &AuthUser,
    query: LearningPageQuery,
) -> Result<LearningTaskPage, AppError> {
    let (p, s) = page(&query)?;
    let mut tx = begin(pool, auth, &[]).await?;
    super::plans::require_legacy_in(&mut tx, auth, None).await?;
    let state = query.state.unwrap_or(LearningTaskState::Active);
    let mut total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_tasks WHERE user_id=$1 AND state=$2 AND private_practice.readable(user_id,wordlist_ids) AND question_type='spelling_zh_to_en' AND follow_along_mode IS NULL AND translation_mode IS NULL")
            .bind(auth.subject)
            .bind(state)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM learning_tasks WHERE user_id=$1 AND state=$2 AND private_practice.readable(user_id,wordlist_ids) AND question_type='spelling_zh_to_en' AND follow_along_mode IS NULL AND translation_mode IS NULL ORDER BY created_at DESC,id DESC LIMIT $3 OFFSET $4").bind(auth.subject).bind(state).bind(i64::from(s)).bind(i64::from(p-1)*i64::from(s)).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    let mut items = vec![];
    for id in ids {
        // A grant may expire or be revoked between pagination and hydration.
        match detail(pool, auth, id).await {
            Ok(item) => items.push(item),
            Err(error) if error.status_code() == axum::http::StatusCode::NOT_FOUND => {
                total -= 1;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(LearningTaskPage {
        items,
        pagination: page_meta(p, s, total),
    })
}
pub async fn history(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    query: LearningPageQuery,
) -> Result<LearningRunPage, AppError> {
    let (rows, pagination) = history_rows(pool, auth, id, query).await?;
    Ok(LearningRunPage {
        items: rows.into_iter().map(|(run, _)| run).collect(),
        pagination,
    })
}

pub(super) async fn history_rows(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    query: LearningPageQuery,
) -> Result<(Vec<(LearningRun, Option<Uuid>)>, crate::api::PaginationMeta), AppError> {
    let (p, s) = page(&query)?;
    let lists = task_lists(pool, auth, id).await?;
    let mut tx = begin_plan_read(pool, auth, &lists).await?;
    let visible: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM learning_tasks WHERE id=$1 AND user_id=$2
         AND private_practice.readable(user_id,wordlist_ids) FOR SHARE",
    )
    .bind(id)
    .bind(auth.subject)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    visible.ok_or_else(|| AppError::not_found("任务不存在"))?;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_runs WHERE task_id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let rows: Vec<RunRow> = sqlx::query_as(
        "SELECT * FROM learning_runs WHERE task_id=$1 AND user_id=$2
         ORDER BY started_at DESC,id DESC LIMIT $3 OFFSET $4 FOR SHARE",
    )
    .bind(id)
    .bind(auth.subject)
    .bind(i64::from(s))
    .bind(i64::from(p - 1) * i64::from(s))
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let mut items = Vec::with_capacity(rows.len());
    crate::private_practice::authorize(&mut tx, auth.subject, &lists).await?;
    for row in rows {
        let qs = questions(&mut tx, row.id).await?;
        // Only active runs can change state when today's source changes.
        let view = if row.state == LearningRunState::Active {
            let access = sources_for_questions(&mut tx, auth, &lists, &row, &qs).await?;
            run_view(&mut tx, &row, &qs, &access).await?
        } else {
            let time = now(&mut tx).await?;
            summarize_run(&mut tx, &row, &qs, row.state, time).await?
        };
        items.push((view, row.cycle_id));
    }
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok((items, page_meta(p, s, total)))
}
