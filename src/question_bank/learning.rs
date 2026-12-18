use super::{algorithm, dto::BankQuestionContent, source};
use crate::{
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{
        dto::{LearningContext, LearningOption},
        question::{AnswerSnapshot, Candidate, CandidatePool, LearningSource, LearningTarget},
        repository::Tx,
    },
    state::AppState,
};
use axum::{
    extract::{FromRequestParts, Request, State},
    http::HeaderMap,
    middleware::Next,
    response::Response,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use uuid::Uuid;
pub const STRICT_POLICY: &str = "strict_tiered_v1";
pub const MIXED_POLICY: &str = "mixed_tiered_v1";
pub const MULTI_SELECT: &str = "multi_select_en_to_zh";
pub const FORM_SPELLING: &str = "form_spelling_zh_to_en";
pub const MULTI_SINGLE_POLICY: &str = "multi_single_v1";
pub const MULTI_SINGLE_SPELLING_POLICY: &str = "multi_single_spelling_v1";

pub fn multi_allows_single(policy: Option<&str>) -> bool {
    matches!(
        policy,
        Some(MULTI_SINGLE_POLICY | MULTI_SINGLE_SPELLING_POLICY)
    )
}
pub fn multi_allows_spelling(policy: Option<&str>) -> bool {
    matches!(policy, Some(MIXED_POLICY | MULTI_SINGLE_SPELLING_POLICY))
}
pub fn structured_capable(headers: &HeaderMap) -> bool {
    meaning_choice_capable(headers)
        && practice_config_capable(headers)
        && strict_capable(headers)
        && wordlist_capable(headers)
        && headers
            .get("x-tsz-learning-capabilities")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|token| token.trim() == "multi-select-v1")
            })
}
pub fn practice_config_capable(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|s| s.trim() == "practice-config-v1"))
}
pub fn is_strict(policy: Option<&str>) -> bool {
    policy == Some(STRICT_POLICY)
}
pub const STRATEGY_VERSION: &str = "tiered_v1";
pub fn strict_capable(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|s| s.trim() == "strict-choice-v1"))
}
pub fn require_strict(headers: &HeaderMap, policy: Option<&str>) -> Result<(), AppError> {
    if policy.is_some_and(|p| {
        ![
            STRICT_POLICY,
            MIXED_POLICY,
            MULTI_SINGLE_POLICY,
            MULTI_SINGLE_SPELLING_POLICY,
        ]
        .contains(&p)
    }) {
        return Err(super::invalid("单选策略无效"));
    }
    if policy.is_some() && !strict_capable(headers) {
        return Err(super::conflict("请更新客户端后使用严格单选任务"));
    }
    if policy == Some(MIXED_POLICY) && !practice_config_capable(headers) {
        return Err(super::conflict("请更新客户端后使用组合题型"));
    }
    Ok(())
}
pub const CHOICE: &str = "choice_zh_to_en";
pub const CHOICE_EN_TO_ZH: &str = "choice_en_to_zh";
pub fn is_choice(kind: Option<&str>) -> bool {
    matches!(kind, Some(CHOICE | CHOICE_EN_TO_ZH | MULTI_SELECT))
}
pub fn meaning_choice_capable(headers: &HeaderMap) -> bool {
    capable(headers)
        && headers
            .get("x-tsz-learning-capabilities")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|token| token.trim() == "choice-en-to-zh-v1")
            })
}
pub const GRADING: &str = "choice_id_v1";
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChoiceSnapshot {
    #[serde(default)]
    pub deferred: bool,
    pub question_id: Uuid,
    pub revision: i64,
    pub content: BankQuestionContent,
    pub options: Vec<LearningOption>,
    pub correct_option_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supplemental_entries: Vec<Uuid>,
}
impl ChoiceSnapshot {
    // Public IDs are reissued when shuffling. Only the frozen spelling joins both lists.
    pub(crate) fn definition_for(&self, option: &LearningOption) -> Result<&str, AppError> {
        Ok(&self.candidate_for(option)?.definition)
    }
    pub(crate) fn candidate_for(
        &self,
        option: &LearningOption,
    ) -> Result<&crate::question_bank::dto::QuestionCandidate, AppError> {
        let mut matches = self
            .content
            .options
            .iter()
            .filter(|o| o.candidate.spelling == option.spelling);
        match (matches.next(), matches.next()) {
            (Some(row), None) => Ok(&row.candidate),
            _ => Err(AppError::internal(anyhow::anyhow!(
                "choice option has no unique snapshot match"
            ))),
        }
    }
}
pub fn capable(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|x| x.trim() == "choice-v1"))
}
pub fn wordlist_capable(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|x| x.trim() == "wordlist-spelling-v1"))
}
pub fn require_wordlist_capability(
    headers: &HeaderMap,
    kind: Option<&str>,
) -> Result<(), AppError> {
    if is_choice(kind) && !wordlist_capable(headers) {
        return Err(super::conflict("此客户端不支持拼写回退，请更新后继续"));
    }
    Ok(())
}
pub fn require_capability(
    headers: &HeaderMap,
    question_type: Option<&str>,
) -> Result<(), AppError> {
    if let Some(kind) = question_type {
        if ![
            "spelling_zh_to_en",
            CHOICE,
            CHOICE_EN_TO_ZH,
            MULTI_SELECT,
            FORM_SPELLING,
            crate::learning_tasks::handwriting::KIND,
        ]
        .contains(&kind)
        {
            return Err(super::invalid("题型无效"));
        }
        if matches!(kind, FORM_SPELLING | MULTI_SELECT) && !structured_capable(headers) {
            return Err(super::conflict("请更新客户端后使用此题型"));
        }
        if kind == crate::learning_tasks::handwriting::KIND
            && !crate::learning_tasks::handwriting::supported(headers)
        {
            return Err(super::conflict("此客户端不支持手写拼写，请更新后继续"));
        }
        if (kind == CHOICE && !capable(headers))
            || (kind == CHOICE_EN_TO_ZH && !meaning_choice_capable(headers))
        {
            return Err(super::conflict("此客户端不支持单选题，请更新后继续"));
        }
    }
    Ok(())
}
pub async fn capability_guard(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let choice_capable = capable(request.headers());
    let mastery_capable = crate::learning_tasks::mastery::capable(request.headers());
    let spelling_capable = wordlist_capable(request.headers());
    let strict = strict_capable(request.headers());
    let configured = practice_config_capable(request.headers());
    let handwriting = crate::learning_tasks::handwriting::supported(request.headers());
    let meaning_choice = meaning_choice_capable(request.headers());
    let follow_along = crate::learning_tasks::plans::mixed_follow_along_capable(request.headers());
    let translation = crate::learning_tasks::translation::capable(request.headers());
    let structured = structured_capable(request.headers());
    let list_meanings = request
        .headers()
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|cap| cap.trim() == "wordlist-meanings-v1"));
    let adaptive = crate::learning_tasks::adaptive::capable(request.headers());
    let skills = crate::learning_tasks::skills::capable(request.headers());
    if skills
        && adaptive
        && structured
        && list_meanings
        && mastery_capable
        && spelling_capable
        && strict
        && configured
        && handwriting
        && follow_along
        && translation
    {
        return Ok(run_with_vary(request, next).await);
    }
    let path = request.uri().path();
    let mut parts = path.trim_start_matches('/').split('/');
    if parts.next() != Some("api") || parts.next() != Some("v1") || parts.next() != Some("me") {
        return Ok(run_with_vary(request, next).await);
    }
    let resource = parts.next().unwrap_or("");
    let id = parts.next().and_then(|s| s.parse::<Uuid>().ok());
    if !["learning-plans", "learning-tasks", "learning-runs"].contains(&resource) || id.is_none() {
        return Ok(run_with_vary(request, next).await);
    }
    let is_run = resource == "learning-runs";
    let creates_cycle = path.contains("/cycles");
    let (mut request_parts, body) = request.into_parts();
    let auth = AuthUser::from_request_parts(&mut request_parts, &state).await?;
    if !skills {
        let sql = if is_run {
            "SELECT EXISTS(SELECT FROM learning_runs WHERE id=$1 AND user_id=$2 AND practice_mode='skill_v1')"
        } else {
            "SELECT EXISTS(SELECT FROM learning_tasks WHERE id=$1 AND user_id=$2 AND generation_policy='skill_v1')"
        };
        if sqlx::query_scalar::<_, bool>(sql)
            .bind(id)
            .bind(auth.subject)
            .fetch_one(&state.pool)
            .await
            .map_err(AppError::internal)?
        {
            return Err(super::conflict("请更新客户端后打开考点练习"));
        }
    }
    if is_run && !list_meanings && sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS(SELECT FROM learning_questions q JOIN learning_runs r ON q.run_id=r.id
          WHERE r.id=$1 AND r.user_id=$2 AND q.answer_snapshot#>>'{multi_select,list_scoped}'='true')")
          .bind(id).bind(auth.subject).fetch_one(&state.pool).await.map_err(AppError::internal)?{
        return Err(super::conflict("请更新客户端后继续词表释义多选练习"));
    }
    if !configured {
        let sql = if is_run {
            "SELECT t.choice_policy FROM learning_runs r JOIN learning_tasks t ON t.id=r.task_id WHERE r.id=$1 AND r.user_id=$2"
        } else {
            "SELECT choice_policy FROM learning_tasks WHERE id=$1 AND user_id=$2"
        };
        let policy: Option<String> = sqlx::query_scalar(sql)
            .bind(id)
            .bind(auth.subject)
            .fetch_optional(&state.pool)
            .await
            .map_err(AppError::internal)?
            .flatten();
        if policy.as_deref() == Some(MIXED_POLICY) {
            return Err(super::conflict("请更新客户端后继续组合题型练习"));
        }
    }
    if creates_cycle && !strict {
        let policy: Option<String> = sqlx::query_scalar(
            "SELECT choice_policy FROM learning_tasks WHERE id=$1 AND user_id=$2",
        )
        .bind(id)
        .bind(auth.subject)
        .fetch_optional(&state.pool)
        .await
        .map_err(AppError::internal)?
        .flatten();
        if policy.is_some() {
            return Err(super::conflict("请更新客户端后管理严格单选任务"));
        }
    }
    let sql = if is_run {
        "SELECT r.question_type,t.generation_policy,r.generation_version='wordlist_all_v1',t.follow_along_mode IS NOT NULL,t.translation_mode IS NOT NULL FROM learning_runs r JOIN learning_tasks t ON t.id=r.task_id WHERE r.id=$1 AND r.user_id=$2"
    } else {
        "SELECT t.question_type,t.generation_policy,EXISTS(SELECT 1 FROM learning_cycles c WHERE c.task_id=t.id AND c.generation_version='wordlist_all_v1'),t.follow_along_mode IS NOT NULL,t.translation_mode IS NOT NULL FROM learning_tasks t WHERE t.id=$1 AND t.user_id=$2"
    };
    let kind: Option<(String, String, bool, bool, bool)> = sqlx::query_as(sql)
        .bind(id)
        .bind(auth.subject)
        .fetch_optional(&state.pool)
        .await
        .map_err(AppError::internal)?;
    if !adaptive
        && kind
            .as_ref()
            .is_some_and(|(_, mode, ..)| mode == crate::learning_tasks::adaptive::MODE)
    {
        return Err(super::conflict("请更新客户端后继续词表练习"));
    }
    if kind.as_ref().is_some_and(|(_, _, _, spoken, written)| {
        (!follow_along && *spoken) || (!translation && *written)
    }) {
        return Err(AppError::not_found(if is_run {
            "轮次不存在"
        } else {
            "任务不存在"
        }));
    }
    if !handwriting
        && kind
            .as_ref()
            .is_some_and(|(kind, _, _, _, _)| kind == crate::learning_tasks::handwriting::KIND)
    {
        return Err(super::conflict("此客户端不支持手写拼写，请更新后继续"));
    }
    if kind.as_ref().is_some_and(|(kind, _, mixed, _, _)| {
        (matches!(kind.as_str(), MULTI_SELECT | FORM_SPELLING) && !structured)
            || (kind == CHOICE_EN_TO_ZH && !meaning_choice)
            || (is_choice(Some(kind))
                && (!choice_capable
                    || ((*mixed
                        || (request_parts.method == axum::http::Method::POST && creates_cycle))
                        && !spelling_capable)))
    }) {
        return Err(super::conflict("此客户端不支持当前练习题型，请更新后继续"));
    }
    if kind
        .as_ref()
        .is_some_and(|(_, mode, _, _, _)| mode == crate::learning_tasks::mastery::MODE)
        && !mastery_capable
    {
        return Err(super::conflict("请更新客户端后使用按掌握情况练习"));
    }
    Ok(run_with_vary(Request::from_parts(request_parts, body), next).await)
}
async fn run_with_vary(request: Request, next: Next) -> Response {
    let learning = request.uri().path().starts_with("/api/v1/me/learning-");
    let mut response = next.run(request).await;
    if learning {
        response.headers_mut().append(
            axum::http::header::VARY,
            axum::http::HeaderValue::from_static("X-TSZ-Learning-Capabilities"),
        );
    }
    response
}
pub async fn fingerprints(
    tx: &mut Tx<'_>,
    entries: &[Uuid],
    usage: crate::lexicon::published::LearningSourceUse,
    loaded: &std::collections::HashMap<Uuid, crate::lexicon::published::CurrentPublication>,
) -> Result<HashSet<String>, AppError> {
    let mut result = HashSet::new();
    // Target snapshots are already locked by source_access. Read only missing
    // options, then project both dialects from the same publication versions.
    for chunk in entries.chunks(64) {
        let missing: Vec<_> = chunk
            .iter()
            .copied()
            .filter(|id| !loaded.contains_key(id))
            .collect();
        let extra = if missing.is_empty() {
            Default::default()
        } else {
            crate::lexicon::published::read_learning_in(tx, &missing).await?
        };
        for profile in ["BrE", "AmE"] {
            let allowed = chunk
                .iter()
                .filter_map(|id| loaded.get(id).or_else(|| extra.get(id)))
                .filter(|p| usage.accepts(p))
                .collect();
            result.extend(
                source::project_documents(allowed, "C2", profile, &HashSet::new())?
                    .regular
                    .into_iter()
                    .map(|c| c.content_fingerprint),
            );
        }
    }
    Ok(result)
}
pub async fn build_pool(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    settings: &LearningContext,
    strict: bool,
    meaning_choice: bool,
    prepare: Option<bool>,
    requested: Option<&HashSet<LearningTarget>>,
) -> Result<CandidatePool, AppError> {
    let mut pool = crate::learning_tasks::question::build_candidates(sources, settings)?;
    pool.restrict_targets(requested);
    let mut ids: Vec<_> = match requested {
        Some(_) => pool.candidates.iter().filter_map(|c| c.entry_id).collect(),
        None => sources.iter().map(|s| s.entry_id).collect(),
    };
    ids.sort();
    ids.dedup();
    let mut targets = Vec::new();
    for chunk in ids.chunks(64) {
        targets.extend(
            source::candidates(tx, chunk, &settings.cefr_level, &settings.english_variant).await?,
        );
    }
    let mut algorithm =
        algorithm::Pool::load(tx, &settings.cefr_level, &settings.english_variant).await?;
    algorithm
        .load_equivalents(
            tx,
            targets.iter().map(|target| target.source.publication_id),
        )
        .await?;
    let mut eligible = Vec::new();
    use super::list_choices::{Direction, Pool};
    let mut list = if let Some(prepare) = prepare {
        let mut list = Pool::for_sources(tx, sources, settings).await?;
        list.prepare = prepare;
        list
    } else {
        Pool::default()
    };
    for mut candidate in pool.candidates {
        if list.applies(&candidate) {
            let direction = if meaning_choice {
                Direction::Meaning
            } else {
                Direction::Spelling
            };
            match list
                .preview(tx, &mut candidate, settings, direction)
                .await?
            {
                Ok(()) => eligible.push(candidate),
                Err(reason) => {
                    pool.choice_failures
                        .insert(candidate.unit_key, reason.into());
                }
            }
            continue;
        }
        let Some(target) = targets.iter().find(|t| {
            Some(t.source.entry_id) == candidate.entry_id
                && Some(t.source.publication_id) == candidate.publication_id
                && Some(t.source.sense_id) == candidate.sense_id
                && Some(t.source.definition_id) == candidate.definition_id
                && candidate.form_ids.contains(&t.source.form_id)
        }) else {
            pool.choice_failures
                .insert(candidate.unit_key.clone(), "target_ineligible".into());
            continue;
        };
        let Some(content) = algorithm
            .content(tx, target, &settings.cefr_level, strict, meaning_choice)
            .await?
        else {
            pool.choice_failures.insert(
                candidate.unit_key.clone(),
                algorithm
                    .failure_reason
                    .unwrap_or("insufficient_distractors")
                    .into(),
            );
            continue;
        };
        if content.prompt.chars().count() > 2000 || content.explanation.chars().count() > 2000 {
            continue;
        }
        if target.accepted_spellings.iter().any(|s| {
            crate::learning_tasks::question::leaks(
                &content.prompt,
                &crate::platform::text::key_v1(s),
            )
        }) {
            continue;
        }
        let digest =
            Sha256::digest(serde_json::to_vec(&target.source).map_err(AppError::internal)?);
        let mut identity = [0; 16];
        identity.copy_from_slice(&digest[..16]);
        candidate.answer.choice = Some(ChoiceSnapshot {
            deferred: true,
            question_id: Uuid::from_bytes(identity),
            revision: 1,
            content,
            options: vec![],
            correct_option_id: String::new(),
            strategy_version: strict.then(|| STRATEGY_VERSION.into()),
            supplemental_entries: algorithm.supplemental_entries.clone(),
        });
        eligible.push(candidate);
    }
    list.queue.flush(tx).await?;
    use crate::learning_tasks::plans::{dto::PracticeQuestionType, readiness::TypeSupply};
    pool.practice_supply.insert(
        PracticeQuestionType::SingleChoice,
        TypeSupply::choice(eligible.len(), &pool.choice_failures),
    );
    pool.candidates = eligible;
    Ok(pool)
}
/// Freeze options only for the learning units selected for this run, in the run transaction.
pub async fn materialize(
    tx: &mut Tx<'_>,
    units: &[&crate::learning_tasks::repository::QuestionRow],
    prepared: &[Candidate],
    settings: &LearningContext,
    spelling_fallback: bool,
    meaning_choice: bool,
    structured: bool,
) -> Result<(), AppError> {
    if !prepared.is_empty() && materialize_prepared(tx, units, prepared, settings).await? {
        return Ok(());
    }
    let mut has_deferred = false;
    let mut target_publications = Vec::new();
    for unit in units {
        if let Some(value) = unit.answer_snapshot.get("choice").filter(|v| !v.is_null()) {
            let c: ChoiceSnapshot =
                serde_json::from_value(value.clone()).map_err(AppError::internal)?;
            // Wordlist selections are drawn when a new question instance exists.
            if c.strategy_version.as_deref() == Some(super::list_choices::VERSION) {
                continue;
            }
            has_deferred |= c.deferred;
            if c.deferred {
                target_publications.push(c.content.target.source.publication_id);
            }
        }
    }
    if !spelling_fallback
        && units.iter().any(|u| {
            u.answer_snapshot
                .get("choice")
                .is_none_or(serde_json::Value::is_null)
        })
    {
        return Err(super::conflict("单选选项已失效，请重新检查来源后继续"));
    }
    if !has_deferred {
        return Ok(());
    }
    let mut algorithm =
        algorithm::Pool::load(tx, &settings.cefr_level, &settings.english_variant).await?;
    algorithm.load_equivalents(tx, target_publications).await?;
    for unit in units {
        let mut answer: AnswerSnapshot =
            serde_json::from_value(unit.answer_snapshot.clone()).map_err(AppError::internal)?;
        let Some(c) = answer.choice.as_mut().filter(|c| {
            c.deferred && c.strategy_version.as_deref() != Some(super::list_choices::VERSION)
        }) else {
            continue;
        };
        let content = algorithm
            .content(
                tx,
                &c.content.target,
                &settings.cefr_level,
                c.strategy_version.is_some(),
                meaning_choice,
            )
            .await?;
        let Some(content) = content else {
            if !spelling_fallback || (structured && !answer.form_spelling) {
                return Err(super::conflict(
                    "当前词库没有足够可靠且不含已知歧义的干扰项，请检查来源后重试",
                ));
            }
            answer.choice = None;
            // Missing distractors do not change the target's existing spelling qualification.
            sqlx::query("UPDATE learning_cycle_units SET answer_snapshot=$2 WHERE id=$1")
                .bind(unit.id)
                .bind(serde_json::to_value(answer).map_err(AppError::internal)?)
                .execute(&mut **tx)
                .await
                .map_err(AppError::internal)?;
            continue;
        };
        source::validate_question(tx, &content).await?;
        c.content = content;
        c.supplemental_entries = algorithm.supplemental_entries.clone();
        freeze_options(c);
        shuffle_answer(&mut answer, None);
        sqlx::query("UPDATE learning_cycle_units SET answer_snapshot=$2 WHERE id=$1")
            .bind(unit.id)
            .bind(serde_json::to_value(answer).map_err(AppError::internal)?)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    Ok(())
}

pub(crate) fn freeze_options(choice: &mut ChoiceSnapshot) {
    choice.options = choice
        .content
        .options
        .iter()
        .map(|o| LearningOption {
            option_id: o.option_id.clone(),
            spelling: o.candidate.spelling.clone(),
        })
        .collect();
    choice.correct_option_id = choice.content.correct_option_id.clone();
    choice.deferred = false;
}

// Only the draw is reusable. Never copy an attempt's option IDs, order or progress.
async fn materialize_prepared(
    tx: &mut Tx<'_>,
    units: &[&crate::learning_tasks::repository::QuestionRow],
    prepared: &[Candidate],
    settings: &LearningContext,
) -> Result<bool, AppError> {
    let mut contents = Vec::with_capacity(units.len());
    let mut ids = Vec::with_capacity(units.len());
    let mut answers = Vec::with_capacity(units.len());
    for unit in units {
        let mut answer: AnswerSnapshot =
            serde_json::from_value(unit.answer_snapshot.clone()).map_err(AppError::internal)?;
        let Some(choice) = answer
            .choice
            .as_mut()
            .filter(|c| c.deferred && c.strategy_version.as_deref() == Some(STRATEGY_VERSION))
        else {
            return Ok(false);
        };
        let Some(draw) = prepared
            .iter()
            .filter(|c| c.source_membership_id == unit.source_membership_id)
            .filter_map(|c| c.answer.choice.as_ref())
            .find(|c| {
                c.content.target == choice.content.target
                    && c.content.question_level == settings.cefr_level
            })
        else {
            return Ok(false);
        };
        contents.push(&draw.content);
        choice.content = draw.content.clone();
        choice
            .supplemental_entries
            .clone_from(&draw.supplemental_entries);
        freeze_options(choice);
        shuffle_answer(&mut answer, None);
        ids.push(unit.id);
        answers.push(serde_json::to_value(answer).map_err(AppError::internal)?);
    }
    source::validate_batch(tx, &contents, &settings.english_variant).await?;
    let changed = sqlx::query(
        "UPDATE learning_cycle_units u SET answer_snapshot=b.answer
         FROM unnest($1::uuid[], $2::jsonb[]) AS b(id,answer) WHERE u.id=b.id",
    )
    .bind(&ids)
    .bind(&answers)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if changed.rows_affected() != units.len() as u64 {
        return Err(super::source_changed());
    }
    Ok(true)
}

pub fn shuffle_answer(value: &mut AnswerSnapshot, previous_correct_position: Option<usize>) {
    if let Some(choice) = &mut value.choice {
        use rand::{RngExt, seq::SliceRandom};

        let mut rng = rand::rng();
        choice.options.shuffle(&mut rng);
        if let Some(position) = previous_correct_position
            && choice
                .options
                .get(position)
                .is_some_and(|option| option.option_id == choice.correct_option_id)
            && choice.options.len() > 1
        {
            let offset = rng.random_range(1..choice.options.len());
            let other = (position + offset) % choice.options.len();
            choice.options.swap(position, other);
        }
        // IDs are fresh and unrelated to bank position; A is never a signal for correctness.
        let old = choice.correct_option_id.clone();
        for option in &mut choice.options {
            let id = Uuid::now_v7().to_string();
            if option.option_id == old {
                choice.correct_option_id = id.clone();
            }
            option.option_id = id;
        }
    }
}
pub fn grade(snapshot: &AnswerSnapshot, input: &str) -> Result<(String, bool), AppError> {
    let choice = snapshot
        .choice
        .as_ref()
        .ok_or_else(|| super::conflict("题目快照缺失"))?;
    if !choice.options.iter().any(|o| o.option_id == input) {
        return Err(super::invalid("所选选项不存在"));
    }
    Ok((input.to_owned(), input == choice.correct_option_id))
}
