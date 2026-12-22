//! Plan creation and cycle operations, reusing task/run/answer facts.
//! Views live in `queries`, run scheduling in `runs`, and source rebinding in `source_refresh`.
//! Main record: tsz/docs/features/task-spelling-creation/.
mod adaptive_pool;
pub(crate) mod admission;
mod check_in;
pub(crate) use check_in::{
    backfill_replacements, refresh_check_in_replacements, run_board_worker, warm_next_board,
};
pub mod dto;
pub mod handler;
pub(crate) mod mixed_questions;
pub(crate) mod preview_cache;
mod queries;
pub(crate) use queries::BoardReads;
pub(crate) mod readiness;
mod runs;
mod source_refresh;
mod spelling_resume;
pub mod starter;
pub mod study;
use super::adaptive;
use super::skills;

use super::{dto::*, question::*, repository::*, service, translation};
use crate::{auth::extract::AuthUser, error::AppError, platform::hash_json as hash};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use dto::*;
pub use queries::{PlanFilter, cycles, detail, history, list};
use queries::{cycle_by_id, summarize};
pub use runs::start;
use sqlx::PgPool;
use uuid::Uuid;

const MULTISELECT_PREPARING: &str = "多选题正在准备，请稍后重新预览";

fn multiselect_preparing(pool: &CandidatePool) -> bool {
    pool.choice_failures
        .values()
        .any(|reason| reason == "preparing_distractors")
}

#[derive(sqlx::FromRow)]
struct PlanMeta {
    skill_text_config: Option<sqlx::types::Json<skills::SkillConfig>>,
    generation_policy: String,
    choice_policy: Option<String>,
    follow_along_mode: Option<String>,
    translation_mode: Option<String>,
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    plan_level: Option<String>,
}
#[derive(sqlx::FromRow)]
struct CycleRow {
    id: Uuid,
    cycle_number: i32,
    state: String,
    total_count: i32,
    settings_snapshot: serde_json::Value,
    generation_version: String,
    grading_version: String,
    earliest_day: NaiveDate,
    created_at: DateTime<Utc>,
    completed_at: Option<DateTime<Utc>>,
}
#[derive(sqlx::FromRow)]
struct Unit {
    #[sqlx(flatten)]
    question: QuestionRow,
    unit_key: String,
    covered_answer_id: Option<Uuid>,
    practice_success_days: i16,
}
async fn meta(tx: &mut Tx<'_>, id: Uuid) -> Result<PlanMeta, AppError> {
    sqlx::query_as("SELECT skill_text_config,generation_policy,choice_policy,follow_along_mode,translation_mode,start_date,end_date,settings_snapshot->>'cefr_level' AS plan_level FROM learning_tasks WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)
}

impl PlanMeta {
    fn extra_questions(&self) -> ExtraQuestions {
        ExtraQuestions {
            prepare_multiselect_review: false,
            follow_along: self
                .follow_along_mode
                .as_deref()
                .map(FollowAlongMode::from_stored),
            translation: self
                .translation_mode
                .as_deref()
                .map(TranslationMode::from_stored),
        }
    }
}
async fn latest(tx: &mut Tx<'_>, id: Uuid) -> Result<CycleRow, AppError> {
    sqlx::query_as("SELECT * FROM learning_cycles WHERE task_id=$1 ORDER BY cycle_number DESC LIMIT 1 FOR UPDATE").bind(id).fetch_one(&mut **tx).await.map_err(AppError::internal)
}
async fn units(tx: &mut Tx<'_>, id: Uuid) -> Result<Vec<Unit>, AppError> {
    units_subset(tx, id, None).await
}

async fn units_subset(
    tx: &mut Tx<'_>,
    id: Uuid,
    selected: Option<&[Uuid]>,
) -> Result<Vec<Unit>, AppError> {
    sqlx::query_as(
        "SELECT id, position, source_wordlist_id, source_membership_id, source_public_generation,
        entry_id, entry_archive_generation, publication_id, pos_id, sense_id, prompt_snapshot,
        answer_snapshot, custom_item_id, id AS cycle_unit_id, 'new' AS practice_kind,
        unit_key, covered_answer_id, practice_success_days,
        NULL::text AS adaptive_result, false AS feedback_pending,
        NULL::jsonb AS translation_progress, false AS spelling_hint_seen
        FROM learning_cycle_units WHERE cycle_id=$1 AND ($2::uuid[] IS NULL OR id=ANY($2)) ORDER BY position",
    )
    .bind(id).bind(selected)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}
enum ReplacementUse {
    MasteryBoard,
    Availability,
    Materialize,
}

fn stale_targets(
    rows: &[Unit],
    access: &SourceAccess,
) -> std::collections::HashMap<LearningTarget, Uuid> {
    rows.iter()
        .map(|u| &u.question)
        .filter(|q| {
            q.answer_snapshot
                .get("multi_select")
                .is_some_and(serde_json::Value::is_object)
                && !access.available(q)
        })
        .filter_map(|q| {
            let entry = q.entry_id?;
            let (publication, generation, eligible) = access.publication_identity(&entry)?;
            if !eligible
                || Some(publication) != q.publication_id
                || Some(generation) != q.entry_archive_generation
                || access.members.get(&(q.source_wordlist_id, entry))
                    != Some(&q.source_membership_id)
                || !access
                    .lists
                    .get(&q.source_wordlist_id)
                    .is_some_and(|(_, g)| *g == q.source_public_generation)
            {
                return None;
            }
            Some((
                (entry, q.pos_id?, q.sense_id?, q.source_membership_id),
                q.id,
            ))
        })
        .collect()
}

/// A withdrawn distractor invalidates the issued exercise. A later batch may
/// use a new exercise over the exact same, still-authorized learning target.
async fn replacement_options(
    tx: &mut Tx<'_>,
    task: &LearningTask,
    cycle: &CycleRow,
    plan: &PlanMeta,
    rows: &[Unit],
    access: &SourceAccess,
    purpose: ReplacementUse,
) -> Result<std::collections::HashMap<Uuid, Candidate>, AppError> {
    use crate::question_bank::learning::MULTI_SELECT;
    let mut result = std::collections::HashMap::new();
    if task.question_type.as_deref() != Some(MULTI_SELECT) {
        return Ok(result);
    }
    let stale = stale_targets(rows, access);
    if stale.is_empty() {
        return Ok(result);
    }
    let settings: LearningContext =
        serde_json::from_value(cycle.settings_snapshot.clone()).map_err(AppError::internal)?;
    // Keep all sources for ambiguity checks and distractors. Only the stale
    // targets need new candidates when reporting availability.
    let targets =
        (!matches!(purpose, ReplacementUse::Materialize)).then(|| stale.keys().copied().collect());
    let start = std::time::Instant::now();
    // Mastery cards count eligible senses, irrespective of question type.
    // Generate actual spelling substitutions before searching for distractors.
    // Only a complete set proves availability. Coverage and issuance need
    // the original preference order and structure groups.
    if matches!(purpose, ReplacementUse::MasteryBoard)
        && crate::question_bank::learning::multi_allows_spelling(plan.choice_policy.as_deref())
        && access.practice_run.is_none()
    {
        let sources = access.learning_sources(&settings.english_variant)?;
        let spelling = structured::configured_pool(
            tx,
            &sources,
            &settings,
            &service::structured_custom(access),
            structured::PoolOptions {
                spelling: true,
                multiple: false,
                prepare: false,
                strict_private: false,
            },
            targets.as_ref(),
            None,
        )
        .await?;
        for candidate in spelling.candidates {
            if let Some(id) = candidate.target().and_then(|key| stale.get(&key)) {
                result.insert(*id, candidate);
            }
        }
        if result.len() == stale.len() {
            tracing::info!(
                event = "plan_replacements",
                targets = stale.len(),
                replaced = result.len(),
                availability_only = true,
                strategy = "spelling",
                elapsed_ms = start.elapsed().as_millis() as u64
            );
            return Ok(result);
        }
        result.clear();
    }
    let pool = service::structured_candidates(
        tx,
        access,
        &settings,
        true,
        plan.choice_policy.as_deref(),
        plan.extra_questions(),
        targets.as_ref(),
    )
    .await?;
    for candidate in pool.candidates {
        if let Some(id) = candidate.target().and_then(|key| stale.get(&key)) {
            result.insert(*id, candidate);
        }
    }
    tracing::info!(
        event = "plan_replacements",
        targets = stale.len(),
        replaced = result.len(),
        availability_only = targets.is_some(),
        elapsed_ms = start.elapsed().as_millis() as u64
    );
    Ok(result)
}
fn schedule(m: &PlanMeta) -> Option<LearningSchedule> {
    m.start_date
        .zip(m.end_date)
        .map(|(start_date, end_date)| LearningSchedule {
            start_date,
            end_date,
        })
}
fn boundary(d: NaiveDate) -> DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).expect("midnight").and_utc() - Duration::hours(4)
}
fn digest(value: &impl serde::Serialize) -> Result<String, AppError> {
    Ok(hash(value)?.iter().map(|b| format!("{b:02x}")).collect())
}
pub(crate) fn mixed_follow_along_capable(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|item| item.trim() == "mixed-follow-along-v1")
        })
}
fn validate(input: &PreviewLearningPlan) -> Result<(), AppError> {
    skills::validate(input)?;
    if input.weak_from_run_id.is_some()
        && input.skill_config.is_none()
        && input.practice_mode.as_deref() != Some(adaptive::MODE)
    {
        return Err(invalid("仅词表直练支持再练薄弱词"));
    }
    if input.translation_mode == Some(TranslationMode::OnlyV1)
        && (input.follow_along_mode.is_some()
            || input.choice_policy.is_some()
            || input
                .question_type
                .as_deref()
                .is_some_and(|kind| kind != "spelling_zh_to_en"))
    {
        return Err(invalid("纯翻译任务只能选择翻译题型"));
    }
    if input.translation_mode.is_some()
        && input.question_type.as_deref() == Some(super::handwriting::KIND)
    {
        return Err(invalid("请使用统一拼写与翻译混练"));
    }
    if matches!(input.follow_along_mode, Some(FollowAlongMode::OnlyV1))
        && (input.choice_policy.is_some()
            || input
                .question_type
                .as_deref()
                .is_some_and(|kind| kind != "spelling_zh_to_en"))
    {
        return Err(invalid("纯跟读任务只能选择跟读题型"));
    }
    use crate::question_bank::learning as choice;
    let kind = input.question_type.as_deref();
    if input.practice_mode.as_deref() == Some(adaptive::MODE)
        && (input.task_type != LearningTaskType::Longterm
            || input.wordlist_ids.len() != 1
            || input.reuse_active
            || matches!(kind, Some(choice::CHOICE | super::handwriting::KIND)))
    {
        return Err(invalid("自适应练习仅适用于单份词表直练"));
    }
    if input.reuse_active
        && (kind != Some(choice::FORM_SPELLING)
            || input.task_type != LearningTaskType::Longterm
            || input.wordlist_ids.len() != 1
            || input.schedule.is_some())
    {
        return Err(invalid("原形拼写续练仅适用于单份词表的长期练习"));
    }
    let policy = input.choice_policy.as_deref();
    let valid_policy = match kind {
        Some(choice::MULTI_SELECT) => matches!(
            policy,
            Some(
                choice::STRICT_POLICY
                    | choice::MIXED_POLICY
                    | choice::MULTI_SINGLE_POLICY
                    | choice::MULTI_SINGLE_SPELLING_POLICY
            )
        ),
        Some(choice::CHOICE | choice::CHOICE_EN_TO_ZH) => matches!(
            policy,
            None | Some(choice::STRICT_POLICY | choice::MIXED_POLICY)
        ),
        _ => policy.is_none(),
    };
    if !valid_policy {
        return Err(invalid("题型与可用的回退策略不匹配"));
    }
    if input
        .practice_mode
        .as_deref()
        .is_some_and(|m| m != super::mastery::MODE && m != adaptive::MODE && m != skills::MODE)
    {
        return Err(invalid("练习模式无效"));
    }
    if input.practice_mode.is_some() && input.daily_question_count.is_some_and(|n| n > 20) {
        return Err(invalid(
            "每次新学和到期复习最多 20 题，含重练总计最多 30 题",
        ));
    }
    if input.question_type.as_deref().is_some_and(|t| {
        ![
            "spelling_zh_to_en",
            crate::question_bank::learning::CHOICE,
            crate::question_bank::learning::CHOICE_EN_TO_ZH,
            super::handwriting::KIND,
            choice::MULTI_SELECT,
            choice::FORM_SPELLING,
        ]
        .contains(&t)
    }) {
        return Err(invalid("题型无效"));
    }
    service::validate(
        input.task_type,
        &input.wordlist_ids,
        input.daily_question_count,
        None,
    )?;
    if input.task_type == LearningTaskType::Longterm && input.schedule.is_some() {
        return Err(invalid("长期任务不设日期计划"));
    }
    Ok(())
}
fn plan_name(value: &str) -> Result<(), AppError> {
    if !(1..=50).contains(&value.trim().chars().count()) {
        return Err(invalid("名称须为 1–50 字"));
    }
    Ok(())
}
fn ceil(r: i64, n: i64) -> i64 {
    (r + n - 1) / n
}
pub fn remaining_days(r: i64, n: i64, a: i64) -> i64 {
    if r == 0 {
        0
    } else if a > 0 {
        1 + ceil((r - a).max(0), n)
    } else {
        ceil(r, n)
    }
}
fn snapshot_structure(snapshot: &serde_json::Value) -> Option<Uuid> {
    snapshot
        .pointer("/multi_select/structure_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|id| id.parse().ok())
}

fn multi_select_batches<T>(
    pending: impl IntoIterator<Item = (T, Option<Uuid>)>,
    limit: usize,
) -> Vec<Vec<T>> {
    use std::collections::{BTreeSet, HashMap};

    let mut batches: Vec<Vec<T>> = Vec::new();
    let mut open = BTreeSet::new();
    let mut next_for_structure = HashMap::new();
    // Assign each unit to the earliest batch that can take it. This preserves the
    // same order as taking one batch from the pending units on each learning day.
    for (unit, structure) in pending {
        let earliest = structure
            .and_then(|id| next_for_structure.get(&id).copied())
            .unwrap_or(0);
        let index = open.range(earliest..).next().copied().unwrap_or_else(|| {
            let index = batches.len();
            batches.push(Vec::new());
            open.insert(index);
            index
        });
        let batch = &mut batches[index];
        batch.push(unit);
        if batch.len() == limit {
            open.remove(&index);
        }
        if let Some(id) = structure {
            next_for_structure.insert(id, index + 1);
        }
    }
    batches
}

fn adaptive_key(
    input: &PreviewLearningPlan,
    settings: &LearningContext,
    candidates: &[Candidate],
) -> Result<Vec<u8>, AppError> {
    let mut words: Vec<_> = candidates
        .iter()
        .map(|c| {
            (
                &c.unit_key,
                c.source_membership_id,
                c.publication_id,
                c.source_public_generation,
                &c.answer.custom_word,
            )
        })
        .collect();
    words.sort_unstable_by_key(|word| word.0);
    hash(&(input, settings, words))
}

mod public_choice;
type FrozenChoice = (CandidatePool, i64, LearningContext);

async fn preview_in(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    input: &PreviewLearningPlan,
    earliest: Option<NaiveDate>,
    include_readiness: bool,
    prepare_multiselect_review: bool,
    frozen: Option<FrozenChoice>,
) -> Result<(LearningPlanPreview, Vec<Candidate>), AppError> {
    validate(input)?;
    let extra = ExtraQuestions {
        prepare_multiselect_review,
        follow_along: input.follow_along_mode,
        translation: input.translation_mode,
    };
    let mut skill_preview = None;
    let (pool, entry_count, settings) = if let Some(prepared) = frozen {
        prepared
    } else if input.skill_config.is_some() {
        let (pool, count, ctx, preview) = skills::prepare(tx, auth, input).await?;
        skill_preview = Some(preview);
        (pool, count, ctx)
    } else if input.practice_mode.as_deref() == Some(adaptive::MODE) {
        adaptive_pool::prepare(tx, auth, input, extra).await?
    } else {
        service::pool_for_policy(tx, auth, &input.wordlist_ids, None, Some(input), extra).await?
    };
    let custom_word_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM wordlist_items WHERE wordlist_id=ANY($1) AND entry_id IS NULL",
    )
    .bind(&input.wordlist_ids)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let at = now(tx).await?;
    let day = business_window(at).0;
    let mut skill_resume = None;
    let mut previous_practice = None;
    if input.skill_config.as_ref().is_some_and(|c| c.direct())
        && let Some(preview) = skill_preview.as_mut()
    {
        let key = hash(&(input, &settings, &pool.candidates))?;
        skill_resume = skills::resume_preview(tx, auth.subject, &key, day, preview).await?;
        let completed: Option<RunRow> = sqlx::query_as(
            "SELECT r.* FROM learning_tasks t JOIN learning_runs r ON r.task_id=t.id
             WHERE t.user_id=$1 AND t.direct_practice_key=$2 AND r.state='completed'
             ORDER BY r.started_at DESC,r.id DESC LIMIT 1",
        )
        .bind(auth.subject)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if let Some(run) = completed
            && let Some(summary) = skills::progress(tx, &run).await?
        {
            previous_practice = Some(PreviousPractice {
                run_id: run.id,
                weak_count: summary.graded_count - summary.independent_correct,
            });
        }
        if input.weak_from_run_id.is_none()
            && let Some(config) = &input.skill_config
            && !config.question_types.iter().any(|k| {
                matches!(
                    k,
                    skills::SkillKind::MultiSelect
                        | skills::SkillKind::Translation
                        | skills::SkillKind::Dictation
                )
            })
        {
            let (kind, policy) = config.stored();
            let legacy: Option<RunRow>=sqlx::query_as(
              "SELECT r.* FROM learning_tasks t JOIN learning_runs r ON r.task_id=t.id
               WHERE t.user_id=$1 AND t.wordlist_ids=$2 AND t.direct_practice_key IS NOT NULL
                 AND t.state='active' AND r.state='active' AND t.generation_policy IN ('adaptive_v1','mastery_v1')
                 AND (t.question_type=$3 OR ($3='form_spelling_zh_to_en' AND t.question_type='spelling_zh_to_en'))
                 AND t.choice_policy IS NOT DISTINCT FROM $4 AND r.settings_snapshot=$5
                 AND t.follow_along_mode IS NULL AND t.translation_mode IS NULL
               ORDER BY r.started_at DESC,r.id DESC LIMIT 1")
              .bind(auth.subject).bind(&input.wordlist_ids).bind(kind).bind(policy).bind(sqlx::types::Json(&settings))
              .fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
            if let Some(run) = legacy {
                let items = questions(tx, run.id).await?;
                let access =
                    sources_for_questions(tx, auth, &input.wordlist_ids, &run, &items).await?;
                if effective_run_state(&run, &items, &access, at) == LearningRunState::Active {
                    preview.legacy_resume_run_id = Some(run.id);
                }
            }
        }
    }
    let count = skill_preview
        .as_ref()
        .map_or(pool.candidates.len() as i64, |p| i64::from(p.main_count));
    let translation_count = (input.translation_mode.is_some()
        || input
            .skill_config
            .as_ref()
            .is_some_and(|c| c.question_types.contains(&skills::SkillKind::Translation)))
    .then(|| {
        pool.candidates
            .iter()
            .filter(|c| {
                c.answer.translation.is_some()
                    || c.alternatives
                        .iter()
                        .any(|a| a.answer.translation.is_some())
            })
            .count() as i64
    });
    let estimated = if input.practice_mode.is_some() {
        None
    } else {
        input.daily_question_count.map(|n| {
            if input.question_type.as_deref() == Some(crate::question_bank::learning::MULTI_SELECT)
            {
                multi_select_batches(
                    pool.candidates
                        .iter()
                        .map(|c| ((), c.answer.multi_select.as_ref().map(|m| m.structure_id))),
                    n as usize,
                )
                .len() as i64
            } else {
                ceil(count, i64::from(n))
            }
        })
    };
    let mut reasons = vec![];
    if input.follow_along_mode.is_some()
        && (count == 0 || input.practice_mode.as_deref() != Some(adaptive::MODE))
        && !pool.candidates.iter().any(|c| {
            c.answer.follow_along.is_some()
                || c.alternatives
                    .iter()
                    .any(|a| a.answer.follow_along.is_some())
        })
    {
        reasons.push("词表中没有符合当前口音的正式示范音，暂不能创建跟读任务".into());
    } else if translation_count == Some(0) && count == 0 {
        reasons.push("这份词表暂无可练的中英例句".into());
    } else if count == 0 && skill_resume.is_some() {
        reasons.push("本轮主练已完成，暂无到期复习".to_owned());
    } else if count == 0
        && input
            .skill_config
            .as_ref()
            .is_some_and(|c| c.question_types.contains(&skills::SkillKind::Dictation))
    {
        reasons.push("这份词表暂无符合当前等级和口音的听写录音，请更换词表或题型".to_owned());
    } else if count == 0 {
        reasons.push(
            if prepare_multiselect_review && multiselect_preparing(&pool) {
                if input.question_type.as_deref()
                    == Some(crate::question_bank::learning::MULTI_SELECT)
                {
                    MULTISELECT_PREPARING
                } else {
                    "单选题正在准备，请稍后重新预览"
                }
            } else if input.question_type.as_deref()
                == Some(crate::question_bank::learning::MULTI_SELECT)
            {
                "所选内容暂不可出所选题型，请查看不可用原因"
            } else if crate::question_bank::learning::is_strict(input.choice_policy.as_deref())
                && pool
                    .choice_preview
                    .as_ref()
                    .is_some_and(|preview| preview.total_count > 0)
            {
                "所选内容暂不可出单选题，请查看暂不可用内容与原因"
            } else {
                "词表中没有可出题内容，请检查中文释义和英文词面"
            }
            .into(),
        );
    }
    let available = input.schedule.as_ref().map(|s| {
        if s.start_date < day && earliest.is_none() {
            reasons.push("开始日期不得早于当前学习日".into());
        }
        if s.end_date < s.start_date {
            reasons.push("结束日期不得早于开始日期".into());
        }
        let first = s.start_date.max(earliest.unwrap_or(day));
        let days = (s.end_date - first).num_days() + 1;
        if estimated.is_some_and(|n| days < n) {
            reasons.push("日期计划容量不足，请调整日期或新建任务".into());
        }
        days.max(0)
    });
    let mut adaptive = None;
    let mut resume_run_id = None;
    if input.practice_mode.as_deref() == Some(adaptive::MODE) {
        let key = adaptive_key(input, &settings, &pool.candidates)?;
        let latest: Option<RunRow> = sqlx::query_as(
            "SELECT r.* FROM learning_tasks t JOIN learning_runs r ON r.task_id=t.id
             WHERE t.user_id=$1 AND t.direct_practice_key=$2
               AND ((t.state='active' AND r.state='active') OR r.state='completed')
             ORDER BY (r.state='active') DESC,r.started_at DESC,r.id DESC LIMIT 1",
        )
        .bind(auth.subject)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if let Some(run) = latest
            && let Some(summary) = adaptive::progress(tx, &run).await?
        {
            if run.state == LearningRunState::Active {
                let items = questions(tx, run.id).await?;
                let access =
                    sources_for_questions(tx, auth, &input.wordlist_ids, &run, &items).await?;
                if effective_run_state(&run, &items, &access, at) == LearningRunState::Active {
                    resume_run_id = Some(run.id);
                    adaptive = Some(summary);
                }
            } else if input.weak_from_run_id.is_none() {
                previous_practice = Some(PreviousPractice {
                    run_id: run.id,
                    weak_count: summary.weak + summary.partial,
                });
            }
        }
    }
    // A continuation can survive more answers in this run, but must not
    // silently create or join another run after completion on a second device.
    let preview_fingerprint = if let Some(snapshot) = &skill_preview {
        digest(&(
            auth.subject,
            input,
            &pool.candidates,
            &settings,
            day,
            earliest,
            snapshot,
            skill_resume,
            &snapshot.frequencies,
        ))?
    } else if let Some(run_id) = resume_run_id {
        digest(&(input, run_id))?
    } else if input.choice_policy.is_some() {
        digest(&(
            input,
            &pool.candidates,
            &pool.choice_preview,
            &settings,
            earliest,
            crate::question_bank::learning::STRATEGY_VERSION,
        ))?
    } else {
        digest(&(input, &pool.candidates, &settings, earliest))?
    };
    learner(tx, auth).await?;
    Ok((
        LearningPlanPreview {
            previous_practice,
            skill_preview,
            adaptive,
            practice_readiness: (include_readiness
                && input.practice_mode.as_deref() == Some(super::mastery::MODE)
                && !input.reuse_active)
                .then(|| readiness::preview(input, &pool)),
            choice: pool.choice_preview,
            translation_count,
            entry_count,
            eligible_count: count,
            custom_word_count,
            exclusions: pool.exclusions,
            settings,
            estimated_learning_days: estimated,
            available_learning_days: available,
            can_create: reasons.is_empty(),
            reasons,
            preview_fingerprint,
            server_time: at,
            business_day: day,
            timezone: "Asia/Shanghai".into(),
        },
        pool.candidates,
    ))
}
pub async fn preview(
    pool: &PgPool,
    auth: &AuthUser,
    input: PreviewLearningPlan,
) -> Result<LearningPlanPreview, AppError> {
    preview_with_handwriting(pool, auth, input, false, false, false, None).await
}

async fn preview_with_handwriting(
    pool: &PgPool,
    auth: &AuthUser,
    input: PreviewLearningPlan,
    allow_handwriting: bool,
    include_readiness: bool,
    prepare_multiselect_review: bool,
    cache: Option<&preview_cache::PreviewCache>,
) -> Result<LearningPlanPreview, AppError> {
    validate(&input)?;
    let start = std::time::Instant::now();
    let mut flight = if let Some(cache) = cache.filter(|_| preview_cache::eligible(&input)) {
        Some(cache.flight(auth, &input)?.lock_owned().await)
    } else {
        None
    };
    let mut tx = begin_plan_read(pool, auth, &input.wordlist_ids).await?;
    let begin_ms = start.elapsed().as_millis() as u64;
    let (p, prepared) = if let Some((prior, _)) =
        spelling_resume::preview(&mut tx, auth, &input, allow_handwriting).await?
    {
        (prior, None)
    } else {
        let stamp = if cache.is_some() {
            preview_cache::stamp(&mut tx, auth, &input).await?
        } else {
            None
        };
        if stamp.is_none() {
            // Private and list-specific previews cannot consume a shared result.
            drop(flight.take());
        }
        if let (Some(cache), Some(key)) = (cache, &stamp)
            && let Some((mut preview, _)) = cache.reuse(&mut tx, auth, &input, None, key).await?
            && (!include_readiness || input.reuse_active || preview.practice_readiness.is_some())
        {
            drop(flight.take());
            if !include_readiness {
                preview.practice_readiness = None;
            }
            learner(&mut tx, auth).await?;
            tx.commit().await.map_err(AppError::internal)?;
            tracing::info!(
                event = "plan_preview",
                begin_ms,
                cache_hit = true,
                elapsed_ms = start.elapsed().as_millis() as u64
            );
            return Ok(preview);
        }
        let generation = std::time::Instant::now();
        // Capture authorized targets before releasing all account and source locks.
        let frozen = if let (Some(cache), Some(key)) = (cache, &stamp) {
            let prepared = public_choice::prepare(pool, tx, auth, &input, cache, key).await?;
            tx = pool.begin().await.map_err(AppError::internal)?;
            Some(prepared)
        } else {
            None
        };
        let (p, candidates) = preview_in(
            &mut tx,
            auth,
            &input,
            None,
            include_readiness,
            prepare_multiselect_review,
            frozen,
        )
        .await?;
        tracing::info!(
            event = "plan_preview",
            begin_ms,
            cache_hit = false,
            generation_ms = generation.elapsed().as_millis() as u64,
            candidates = candidates.len()
        );
        let prepared = if let Some(stamp) = stamp {
            tx.commit().await.map_err(AppError::internal)?;
            tx = begin_plan_read(pool, auth, &input.wordlist_ids).await?;
            let settings = learner(&mut tx, auth).await?;
            if settings.cefr_level != p.settings.cefr_level
                || settings.english_variant != p.settings.english_variant
                || preview_cache::stamp(&mut tx, auth, &input).await?.as_ref() != Some(&stamp)
                || business_window(now(&mut tx).await?).0 != p.business_day
            {
                return Err(conflict("来源或学习设置已变化，请重新预览"));
            }
            Some((stamp, candidates))
        } else {
            None
        };
        (p, prepared)
    };
    tx.commit().await.map_err(AppError::internal)?;
    if let (Some(cache), Some((stamp, candidates))) = (cache, prepared) {
        cache.store(stamp, &p, candidates, None);
    }
    Ok(p)
}
async fn write_cycle(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    task_id: Uuid,
    predecessor: Option<&CycleRow>,
    earliest: NaiveDate,
    (settings, skill_preview): (&LearningContext, Option<&skills::SkillPreview>),
    candidates: &[Candidate],
) -> Result<Uuid, AppError> {
    let id = Uuid::now_v7();
    let choice = candidates
        .iter()
        .any(|c| c.answer.choice.is_some() || c.answer.multi_select.is_some());
    sqlx::query("INSERT INTO learning_cycles(id,task_id,user_id,cycle_number,state,total_count,settings_snapshot,generation_version,grading_version,after_cycle_id,earliest_day) VALUES($1,$2,$3,$4,'active',$5,$6,$7,$8,$9,$10)").bind(id).bind(task_id).bind(auth.subject).bind(predecessor.map_or(1, |c| c.cycle_number+1)).bind(candidates.len() as i32).bind(serde_json::to_value(settings).map_err(AppError::internal)?).bind(WORDLIST_GENERATION_VERSION).bind(if choice {WORDLIST_GRADING_VERSION} else {GRADING_VERSION}).bind(predecessor.map(|c|c.id)).bind(earliest).execute(&mut **tx).await.map_err(AppError::internal)?;
    // Keep the parameter count and temporary answer snapshots bounded. All
    // chunks belong to the same transaction, including the cycle header.
    const BATCH: usize = 100;
    for (index, chunk) in candidates.chunks(BATCH).enumerate() {
        let mut insert = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "INSERT INTO learning_cycle_units(
                id,cycle_id,position,source_wordlist_id,source_revision,source_membership_id,
                source_public_generation,entry_id,entry_archive_generation,publication_id,pos_id,
                sense_id,definition_id,form_ids,unit_key,prompt_snapshot,answer_snapshot,
                fingerprint,custom_item_id,adaptive) ",
        );
        let hashes = chunk.iter().map(hash).collect::<Result<Vec<_>, _>>()?;
        insert.push_values(
            chunk.iter().zip(hashes).enumerate(),
            |mut row, (offset, (c, fingerprint))| {
                let mut answer = c.answer.clone();
                if let Some(choice) = answer.choice.as_mut().filter(|v| {
                    v.strategy_version.as_deref()
                        != Some(crate::question_bank::learning::SKILL_CHOICE)
                }) {
                    choice.deferred = true;
                    choice.content.options.clear();
                    choice.content.correct_option_id.clear();
                    choice.content.explanation.clear();
                }
                row.push_bind(Uuid::now_v7())
                    .push_bind(id)
                    .push_bind((index * BATCH + offset) as i32)
                    .push_bind(c.source_wordlist_id)
                    .push_bind(c.source_revision)
                    .push_bind(c.source_membership_id)
                    .push_bind(c.source_public_generation)
                    .push_bind(c.entry_id)
                    .push_bind(c.entry_archive_generation)
                    .push_bind(c.publication_id)
                    .push_bind(c.pos_id)
                    .push_bind(c.sense_id)
                    .push_bind(c.definition_id)
                    .push_bind(&c.form_ids)
                    .push_bind(&c.unit_key)
                    .push_bind(sqlx::types::Json(&c.prompt))
                    .push_bind(sqlx::types::Json(answer))
                    .push_bind(fingerprint)
                    .push_bind(c.custom_item_id)
                    .push_bind(
                        (!c.alternatives.is_empty())
                            .then(|| sqlx::types::Json(adaptive::Track::new(c))),
                    );
            },
        );
        insert
            .build()
            .persistent(chunk.len() == BATCH)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    if choice && skill_preview.is_none() {
        sqlx::query(include_str!("initial_choice_batch.sql"))
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    if let Some(summary) = skill_preview {
        skills::register(tx, id, &summary.frequencies, candidates).await?;
    }
    Ok(id)
}
// An upgraded client may finish a matching older run before starting a
// new one. Keep the original scope hash and recheck current run access.
async fn unfinished_legacy_practice(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
    key: &[u8],
) -> Result<Option<Uuid>, AppError> {
    let candidate: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT t.id, r.id FROM learning_tasks t
         JOIN LATERAL (
           SELECT id, state FROM learning_runs
           WHERE task_id=t.id AND user_id=t.user_id AND cycle_id=(
             SELECT id FROM learning_cycles WHERE task_id=t.id ORDER BY cycle_number DESC LIMIT 1
           )
           ORDER BY started_at DESC, id DESC LIMIT 1
         ) r ON r.state='active'
         WHERE t.user_id=$1 AND t.state='active' AND t.direct_practice_key=$2
         FOR UPDATE OF t",
    )
    .bind(auth.subject)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let Some((task_id, run_id)) = candidate else {
        return Ok(None);
    };
    let row = run(tx, auth, run_id).await?;
    let items = questions(tx, run_id).await?;
    let access = sources_for_questions(tx, auth, lists, &row, &items).await?;
    if effective_run_state(&row, &items, &access, now(tx).await?) != LearningRunState::Active {
        return Ok(None);
    }
    let answers = answers(tx, run_id).await?;
    Ok(has_answerable_question(&items, &answers, &access).then_some(task_id))
}

pub async fn create(
    pool: &PgPool,
    auth: &AuthUser,
    input: CreateLearningPlan,
    reuse_handwriting: bool,
) -> Result<LearningPlan, AppError> {
    create_with_cache(pool, auth, input, reuse_handwriting, None).await
}

async fn create_with_cache(
    pool: &PgPool,
    auth: &AuthUser,
    input: CreateLearningPlan,
    reuse_handwriting: bool,
    cache: Option<&preview_cache::PreviewCache>,
) -> Result<LearningPlan, AppError> {
    let h = hash(&input)?;
    let mut receipt = begin(pool, auth, &[]).await?;
    let prior = service::create_receipt(&mut receipt, auth, input.idempotency_key, &h).await?;
    receipt.commit().await.map_err(AppError::internal)?;
    if let Some(id) = prior {
        return detail(pool, auth, id).await;
    }
    if input.practice_mode.as_deref() == Some(adaptive::MODE) && !input.reuse_active {
        return Err(invalid("自适应练习仅支持词表直练"));
    }
    plan_name(&input.name)?;
    validate(&input.preview())?;
    if input.reuse_active
        && (input.task_type != LearningTaskType::Longterm
            || input.wordlist_ids.len() != 1
            || input.schedule.is_some())
    {
        return Err(invalid("词表续练仅支持单份词表的长期练习"));
    }
    let mut tx = begin(pool, auth, &input.wordlist_ids).await?;
    if let Some(id) = service::create_receipt(&mut tx, auth, input.idempotency_key, &h).await? {
        tx.commit().await.map_err(AppError::internal)?;
        return detail(pool, auth, id).await;
    }
    let configuration = input.preview();
    if let Some((prior, id)) =
        spelling_resume::preview(&mut tx, auth, &configuration, reuse_handwriting).await?
    {
        if prior.preview_fingerprint != input.preview_fingerprint {
            return Err(conflict("续练进度已变化，请重新核对预览"));
        }
        sqlx::query("INSERT INTO learning_plan_reuse_receipts(user_id,request_key,request_hash,task_id) VALUES($1,$2,$3,$4)")
            .bind(auth.subject).bind(input.idempotency_key).bind(&h).bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
        tx.commit().await.map_err(AppError::internal)?;
        return detail(pool, auth, id).await;
    }
    let stamp = if cache.is_some() {
        preview_cache::stamp(&mut tx, auth, &configuration).await?
    } else {
        None
    };
    let cached = if let (Some(cache), Some(stamp)) = (cache, &stamp) {
        cache
            .reuse(
                &mut tx,
                auth,
                &configuration,
                Some(&input.preview_fingerprint),
                stamp,
            )
            .await?
    } else {
        None
    };
    let (p, candidates) = match cached {
        Some(prepared) => prepared,
        None if let (Some(cache), Some(key)) = (cache, &stamp) => {
            // An expired or evicted snapshot is a normal case, including on a
            // different replica. Prepare without the writer's account locks.
            let data = public_choice::prepare(pool, tx, auth, &configuration, cache, key).await?;
            tx = pool.begin().await.map_err(AppError::internal)?;
            let prepared = preview_in(
                &mut tx,
                auth,
                &configuration,
                None,
                false,
                false,
                Some(data),
            )
            .await?;
            tx.commit().await.map_err(AppError::internal)?;
            tx = begin(pool, auth, &input.wordlist_ids).await?;
            if let Some(id) =
                service::create_receipt(&mut tx, auth, input.idempotency_key, &h).await?
            {
                tx.commit().await.map_err(AppError::internal)?;
                return detail(pool, auth, id).await;
            }
            let (settings, _, _) =
                service::plan_sources(&mut tx, auth, &input.wordlist_ids).await?;
            preview_cache::lock_choice_dependencies(&mut tx, &prepared.1).await?;
            if settings.cefr_level != prepared.0.settings.cefr_level
                || settings.english_variant != prepared.0.settings.english_variant
                || preview_cache::stamp(&mut tx, auth, &configuration).await? != stamp
                || business_window(now(&mut tx).await?).0 != prepared.0.business_day
            {
                return Err(conflict("来源或学习设置已变化，请重新预览"));
            }
            prepared
        }
        None => preview_in(&mut tx, auth, &configuration, None, false, false, None).await?,
    };
    if p.preview_fingerprint != input.preview_fingerprint {
        if input.practice_mode.as_deref() == Some(adaptive::MODE) {
            return Err(conflict("续练进度已变化，请重新核对预览"));
        }
        return Err(conflict("题量、来源或学习设置已变化，请重新核对预览后创建"));
    }
    if p.skill_preview.is_none()
        && p.choice.as_ref().is_some_and(|c| c.unavailable_count > 0)
        && !input.accept_partial_choice
    {
        return Err(invalid(
            if input.question_type.as_deref() == Some(crate::question_bank::learning::MULTI_SELECT)
            {
                "部分内容暂不可出所选题型，请确认可用范围"
            } else {
                "部分内容暂不可出单选，请核对预览并确认仅使用可用内容创建"
            },
        ));
    }
    if !p.can_create {
        return Err(invalid(&p.reasons.join("；")).with_detail_template(
            crate::i18n::errors::DetailTemplate::LearningPlanReasons(p.reasons),
        ));
    }
    let direct_keys = if input.skill_config.as_ref().is_some_and(|c| c.direct()) {
        Some((hash(&(&configuration, &p.settings, &candidates))?, None))
    } else if input.practice_mode.as_deref() == Some(adaptive::MODE) {
        Some((
            adaptive_key(&configuration, &p.settings, &candidates)?,
            None,
        ))
    } else if input.reuse_active {
        let mut scope: Vec<_> = candidates
            .iter()
            .cloned()
            .map(|mut candidate| {
                candidate.answer.choice = None;
                candidate.answer.multi_select = None;
                candidate.answer.multi_select_variants.clear();
                candidate
            })
            .collect();
        // Choice availability can reorder the pool without changing its learning targets.
        scope.sort_by(|a, b| a.unit_key.cmp(&b.unit_key));
        use crate::question_bank::learning::{CHOICE, CHOICE_EN_TO_ZH};
        let mut configuration = configuration;
        configuration.reuse_active = false;
        let key = hash(&(&configuration, &p.settings, &scope))?;
        let legacy_kind = match configuration.question_type.as_deref() {
            Some(CHOICE_EN_TO_ZH) => Some(CHOICE),
            None | Some("spelling_zh_to_en") if reuse_handwriting => Some(super::handwriting::KIND),
            _ => None,
        };
        let legacy_key = legacy_kind
            .map(|kind| {
                configuration.question_type = Some(kind.into());
                hash(&(&configuration, &p.settings, &scope))
            })
            .transpose()?;
        Some((key, legacy_key))
    } else {
        None
    };
    if let Some((key, legacy_key)) = &direct_keys {
        let mut prior: Option<Uuid> = sqlx::query_scalar("SELECT id FROM learning_tasks WHERE user_id=$1 AND state='active' AND direct_practice_key=$2 FOR UPDATE")
            .bind(auth.subject).bind(key).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        // Creation recomputed the preview under the account lock. A task
        // with no run yet is still startable; an invalidated run is not.
        if input.practice_mode.as_deref() == Some(adaptive::MODE)
            && p.adaptive.is_none()
            && let Some(id) = prior
            && adaptive::retire_run(&mut tx, id).await?
        {
            prior = None;
        }
        if prior.is_none()
            && let Some(legacy_key) = legacy_key
        {
            prior =
                unfinished_legacy_practice(&mut tx, auth, &input.wordlist_ids, legacy_key).await?;
        }
        if let Some(id) = prior {
            sqlx::query("INSERT INTO learning_plan_reuse_receipts(user_id,request_key,request_hash,task_id) VALUES($1,$2,$3,$4)")
                .bind(auth.subject).bind(input.idempotency_key).bind(&h).bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
            tx.commit().await.map_err(AppError::internal)?;
            return detail(pool, auth, id).await;
        }
    }
    let id = Uuid::now_v7();
    let s = input.schedule.as_ref();
    let (stored_kind, stored_policy) = input.skill_config.as_ref().map_or(
        (
            input
                .question_type
                .as_deref()
                .unwrap_or("spelling_zh_to_en"),
            input.choice_policy.as_deref(),
        ),
        |c| c.stored(),
    );
    sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,daily_question_count,ends_at,create_key,create_hash,generation_policy,start_date,end_date,question_type,choice_policy,follow_along_mode,translation_mode,settings_snapshot) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$13,$10,$11,$12,$14,$15,$16,$17)")
 .bind(id).bind(auth.subject).bind(input.name.trim()).bind(input.task_type).bind(&input.wordlist_ids).bind(input.daily_question_count).bind(s.map(|s|boundary(s.end_date+Duration::days(1)))).bind(input.idempotency_key).bind(h).bind(s.map(|s|s.start_date)).bind(s.map(|s|s.end_date)).bind(stored_kind).bind(input.practice_mode.as_deref().unwrap_or("coverage_v1")).bind(stored_policy).bind(input.follow_along_mode.map(FollowAlongMode::as_str)).bind(input.translation_mode.map(TranslationMode::as_str)).bind(serde_json::to_value(&p.settings).map_err(AppError::internal)?).execute(&mut *tx).await.map_err(AppError::internal)?;
    if let Some(config) = input.skill_config.as_ref().filter(|c| c.text) {
        sqlx::query("UPDATE learning_tasks SET skill_text_config=$2 WHERE id=$1")
            .bind(id)
            .bind(sqlx::types::Json(config))
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
    }
    if let Some((key, _)) = direct_keys {
        sqlx::query("UPDATE learning_tasks SET direct_practice_key=$2 WHERE id=$1")
            .bind(id)
            .bind(key)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
    }
    let cycle_id = write_cycle(
        &mut tx,
        auth,
        id,
        None,
        s.map_or(p.business_day, |s| s.start_date),
        (&p.settings, p.skill_preview.as_ref()),
        &candidates,
    )
    .await?;
    learner(&mut tx, auth).await?;
    ensure_cycle_sources(&mut tx, auth, &input.wordlist_ids, cycle_id).await?;
    // Recompute only time-dependent validation after source/entry locks.
    let end = business_window(now(&mut tx).await?).0;
    if s.is_some_and(|s| s.start_date < end) {
        return Err(conflict("学习日已变化，请核对日期后重试"));
    }
    let prepared = if let (Some(cache), Some(stamp)) = (cache, stamp)
        && preview_cache::unchanged(&mut tx, &stamp).await?
    {
        Some((cache, stamp))
    } else {
        None
    };
    tx.commit().await.map_err(AppError::internal)?;
    if let Some((cache, stamp)) = prepared {
        cache.store(stamp, &p, candidates, Some(cycle_id));
    }
    detail(pool, auth, id).await
}
async fn ensure_cycle_sources(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    lists: &[Uuid],
    id: Uuid,
) -> Result<(), AppError> {
    let rows = units(tx, id).await?;
    let refs: Vec<_> = rows.iter().map(|u| &u.question).collect();
    let access = super::repository::sources_for_units(tx, auth, lists, &refs).await?;
    if rows.iter().any(|u| !access.can_practice(&u.question)) {
        return Err(unavailable());
    }
    Ok(())
}
pub async fn require_legacy(
    pool: &PgPool,
    auth: &AuthUser,
    id: Option<Uuid>,
) -> Result<(), AppError> {
    let mut tx = begin(pool, auth, &[]).await?;
    require_legacy_in(&mut tx, auth, id).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(())
}
pub(super) async fn require_legacy_in(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    id: Option<Uuid>,
) -> Result<(), AppError> {
    let has:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM learning_tasks WHERE user_id=$1 AND private_practice.readable(user_id,wordlist_ids) AND ($2::uuid IS NULL OR id=$2) AND generation_policy<>'legacy_v1' AND ($2::uuid IS NOT NULL OR (question_type='spelling_zh_to_en' AND follow_along_mode IS NULL AND translation_mode IS NULL)))").bind(auth.subject).bind(id).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    if has {
        return Err(conflict("任务功能已更新，请刷新页面后继续"));
    }
    Ok(())
}
pub(super) async fn cancel_cycles(tx: &mut Tx<'_>, id: Uuid) -> Result<(), AppError> {
    sqlx::query("UPDATE learning_cycles SET state='cancelled' WHERE task_id=$1 AND state='active'")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}
pub(super) async fn cover(
    tx: &mut Tx<'_>,
    unit: Option<Uuid>,
    answer: Uuid,
) -> Result<(), AppError> {
    if let Some(unit) = unit {
        let cycle:Option<Uuid>=sqlx::query_scalar("UPDATE learning_cycle_units SET covered_answer_id=$2 WHERE id=$1 AND covered_answer_id IS NULL RETURNING cycle_id").bind(unit).bind(answer).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
        let Some(cycle) = cycle else {
            return Ok(());
        };
        sqlx::query("UPDATE learning_cycles SET state='completed',completed_at=clock_timestamp() WHERE id=$1 AND state='active' AND NOT EXISTS(SELECT 1 FROM learning_tasks t WHERE t.id=learning_cycles.task_id AND t.generation_policy IN ('mastery_v1','skill_v1')) AND NOT EXISTS(SELECT 1 FROM learning_cycle_units WHERE cycle_id=$1 AND covered_answer_id IS NULL)").bind(cycle).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    Ok(())
}
pub async fn rename(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: RenameLearningTask,
) -> Result<LearningPlan, AppError> {
    let mut tx = begin(pool, auth, &[]).await?;
    task(&mut tx, auth, id).await?;
    if meta(&mut tx, id).await?.generation_policy != "legacy_v1" {
        plan_name(&input.name)?;
    }
    tx.commit().await.map_err(AppError::internal)?;
    service::rename(pool, auth, id, input).await?;
    detail(pool, auth, id).await
}
pub async fn archive(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: ArchiveLearningTask,
) -> Result<LearningPlan, AppError> {
    service::archive(pool, auth, id, input).await?;
    detail(pool, auth, id).await
}
async fn cycle_preview_in(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    t: &LearningTask,
    m: &PlanMeta,
    input: &PreviewLearningCycle,
    prepare_multiselect_review: bool,
) -> Result<(LearningCyclePreview, Vec<Candidate>, CycleRow), AppError> {
    if input.operation == CycleOperation::RefreshSources {
        return source_refresh::preview_in(tx, auth, t, m, input, prepare_multiselect_review).await;
    }
    if m.generation_policy != "coverage_v1" {
        return Err(conflict("此模式不支持整轮重建；掌握任务请重新确认来源"));
    }
    let c = latest(tx, t.id).await?;
    if c.id != input.after_cycle_id || t.revision != input.expected_revision {
        return Err(conflict("任务或当前轮次已变化，请刷新"));
    }
    let rows = units(tx, c.id).await?;
    let current_id:Option<Uuid>=sqlx::query_scalar("SELECT id FROM learning_runs WHERE cycle_id=$1 AND state='active' ORDER BY started_at DESC LIMIT 1").bind(c.id).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    let rr = if let Some(id) = current_id {
        Some(run(tx, auth, id).await?)
    } else {
        None
    };
    let old = summarize(tx, auth, t, &c, &rows, rr.as_ref()).await?;
    if (input.operation == CycleOperation::Next && c.state != "completed")
        || (input.operation == CycleOperation::RestartBlocked
            && (c.state != "active" || old.blocked_count == 0))
    {
        return Err(conflict("当前轮次不允许此操作"));
    }
    let at = now(tx).await?;
    let day = business_window(at).0;
    if t.state != LearningTaskState::Active || t.ends_at.is_some_and(|e| e <= at) {
        return Err(unavailable());
    }
    let mut earliest = day;
    if t.task_type == LearningTaskType::Daily {
        if input.operation == CycleOperation::Next {
            earliest = day.max(
                business_window(c.completed_at.expect("completed timestamp")).0 + Duration::days(1),
            );
        } else {
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM learning_answers a JOIN learning_runs r ON r.id=a.run_id WHERE r.task_id=$1 AND a.accepted_at >= $2 AND a.accepted_at < $3) OR EXISTS(SELECT 1 FROM learning_completions WHERE task_id=$1 AND business_day=$4)").bind(t.id).bind(boundary(day)).bind(boundary(day+Duration::days(1))).bind(day).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
            if used {
                earliest = day + Duration::days(1);
            }
        }
        earliest = earliest.max(m.start_date.unwrap_or(day));
    }
    let req = PreviewLearningPlan {
        skill_config: None,
        weak_from_run_id: None,
        reuse_active: false,
        follow_along_mode: m
            .follow_along_mode
            .as_deref()
            .map(FollowAlongMode::from_stored),
        translation_mode: m.extra_questions().translation,
        choice_policy: m.choice_policy.clone(),
        practice_mode: None,
        question_type: t.question_type.clone(),
        task_type: t.task_type,
        wordlist_ids: t.wordlist_ids.clone(),
        daily_question_count: t.daily_question_count,
        schedule: schedule(m),
    };
    let frozen = if let Some(level) = m.plan_level.as_deref() {
        Some(
            service::pool_for_policy(
                tx,
                auth,
                &req.wordlist_ids,
                Some(level),
                Some(&req),
                ExtraQuestions {
                    prepare_multiselect_review,
                    follow_along: req.follow_along_mode,
                    translation: req.translation_mode,
                },
            )
            .await?,
        )
    } else {
        None
    };
    let (p, cs) = preview_in(
        tx,
        auth,
        &req,
        Some(earliest),
        false,
        prepare_multiselect_review,
        frozen,
    )
    .await?;
    if p.business_day != day {
        return Err(conflict("学习日已变化，请重新核对新轮计划"));
    }
    Ok((
        LearningCyclePreview {
            source_refresh: None,
            preview: p,
            earliest_day: earliest,
            previous_covered_count: old.covered_count,
            previous_total_count: old.total_count,
            previous_blocked_count: old.blocked_count,
        },
        cs,
        c,
    ))
}
async fn cycle_preview(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: PreviewLearningCycle,
    prepare_multiselect_review: bool,
) -> Result<LearningCyclePreview, AppError> {
    let lists = task_lists(pool, auth, id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    let t = task(&mut tx, auth, id).await?;
    let m = meta(&mut tx, id).await?;
    let (p, _, _) =
        cycle_preview_in(&mut tx, auth, &t, &m, &input, prepare_multiselect_review).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(p)
}
async fn cycle_receipt(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    key: Uuid,
    h: &[u8],
) -> Result<Option<Uuid>, AppError> {
    let r:Option<(Uuid,Vec<u8>)>=sqlx::query_as("SELECT result_cycle_id,request_hash FROM learning_cycle_requests WHERE user_id=$1 AND idempotency_key=$2").bind(auth.subject).bind(key).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    if let Some((id, old)) = r {
        service::match_hash(&old, h)?;
        Ok(Some(id))
    } else {
        Ok(None)
    }
}
pub async fn cycle_create(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    input: CreateLearningCycle,
) -> Result<LearningCycle, AppError> {
    let h = hash(&(id, &input))?;
    let mut receipt = begin(pool, auth, &[]).await?;
    let prior = cycle_receipt(&mut receipt, auth, input.idempotency_key, &h).await?;
    receipt.commit().await.map_err(AppError::internal)?;
    if let Some(result) = prior {
        return cycle_by_id(pool, auth, id, result).await;
    }
    let lists = task_lists(pool, auth, id).await?;
    let mut tx = begin(pool, auth, &lists).await?;
    let t = task(&mut tx, auth, id).await?;
    if let Some(result) = cycle_receipt(&mut tx, auth, input.idempotency_key, &h).await? {
        tx.commit().await.map_err(AppError::internal)?;
        return cycle_by_id(pool, auth, id, result).await;
    }
    let m = meta(&mut tx, id).await?;
    let req = PreviewLearningCycle {
        operation: input.operation,
        after_cycle_id: input.after_cycle_id,
        expected_revision: input.expected_revision,
    };
    let (p, candidates, c) = cycle_preview_in(&mut tx, auth, &t, &m, &req, false).await?;
    if p.preview.preview_fingerprint != input.preview_fingerprint {
        return Err(conflict("新轮内容或开始日期已变化，请重新核对"));
    }
    if p.preview
        .choice
        .as_ref()
        .is_some_and(|c| c.unavailable_count > 0)
        && !input.accept_partial_choice
    {
        return Err(invalid(
            if t.question_type.as_deref() == Some(crate::question_bank::learning::MULTI_SELECT) {
                "部分内容暂不可出所选题型，请确认可用范围"
            } else {
                "部分内容暂不可出单选，请确认仅使用可用内容开启新轮"
            },
        ));
    }
    if !p.preview.can_create {
        return Err(invalid(&p.preview.reasons.join("；")).with_detail_template(
            crate::i18n::errors::DetailTemplate::LearningPlanReasons(p.preview.reasons),
        ));
    }
    let refreshed = if input.operation == CycleOperation::RefreshSources {
        Some(source_refresh::apply(&mut tx, &c, &candidates).await?)
    } else {
        None
    };
    let result = if refreshed.is_some() {
        c.id
    } else {
        if input.operation == CycleOperation::RestartBlocked {
            cancel_cycles(&mut tx, id).await?;
            sqlx::query(
                "UPDATE learning_runs SET state='cancelled' WHERE task_id=$1 AND state='active'",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        }
        write_cycle(
            &mut tx,
            auth,
            id,
            Some(&c),
            p.earliest_day,
            (&p.preview.settings, p.preview.skill_preview.as_ref()),
            &candidates,
        )
        .await?
    };
    sqlx::query("INSERT INTO learning_cycle_requests(user_id,idempotency_key,request_hash,task_id,after_cycle_id,operation,result_cycle_id) VALUES($1,$2,$3,$4,$5,$6,$7)").bind(auth.subject).bind(input.idempotency_key).bind(h).bind(id).bind(c.id).bind(match input.operation {CycleOperation::Next=>"next",CycleOperation::RestartBlocked=>"restart_blocked",CycleOperation::RefreshSources=>"refresh_sources"}).bind(result).execute(&mut *tx).await.map_err(AppError::internal)?;
    if let Some(ids) = refreshed {
        source_refresh::ensure_sources(&mut tx, auth, &lists, c.id, &ids).await?;
    } else {
        ensure_cycle_sources(&mut tx, auth, &lists, result).await?;
    }
    learner(&mut tx, auth).await?;
    let end = now(&mut tx).await?;
    if business_window(end).0 != p.preview.business_day || t.ends_at.is_some_and(|e| e <= end) {
        return Err(conflict("学习日已变化，请核对新轮计划"));
    }
    tx.commit().await.map_err(AppError::internal)?;
    cycle_by_id(pool, auth, id, result).await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn estimates_include_today_remaining_quota() {
        assert_eq!(remaining_days(175, 100, 40), 3);
        assert_eq!(remaining_days(175, 100, 100), 2);
        assert_eq!(remaining_days(175, 100, 0), 2);
        assert_eq!(remaining_days(35, 100, 35), 1);
        assert_eq!(remaining_days(0, 100, 0), 0);
    }
}

#[cfg(test)]
mod structured_policy_tests {
    use super::*;

    #[test]
    fn structured_plans_reject_an_implicit_or_unrelated_fallback_policy() {
        let mut plan = PreviewLearningPlan {
            skill_config: None,
            weak_from_run_id: None,
            reuse_active: false,
            choice_policy: Some("multi_single_v1".into()),
            follow_along_mode: None,
            translation_mode: None,
            practice_mode: None,
            question_type: Some("multi_select_en_to_zh".into()),
            task_type: LearningTaskType::Longterm,
            wordlist_ids: vec![Uuid::now_v7()],
            daily_question_count: None,
            schedule: None,
        };
        assert!(validate(&plan).is_ok());
        plan.choice_policy = None;
        assert!(validate(&plan).is_err());
        plan.question_type = Some("form_spelling_zh_to_en".into());
        assert!(validate(&plan).is_ok());
        plan.choice_policy = Some("multi_single_v1".into());
        assert!(validate(&plan).is_err());
        plan.question_type = Some("choice_en_to_zh".into());
        assert!(validate(&plan).is_err());
    }
}
