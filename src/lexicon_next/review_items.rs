//! Current example evidence and explicit, version-bound editorial confirmations.
use super::{
    assistant_contract::{EntryAssistantConfirm, EntryAssistantConfirmed, EntryAssistantLocale},
    example_review_agent::{self, Item, Outcome, Recover, ReviewState, Verdict},
    model::NextEntry,
    publication_model::NextPublicationIssue,
    sentence_model::NextSentence,
};
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath},
    error::{AppError, ErrorCode},
    state::AppState,
    test_resources,
};
use axum::{Json, extract::State, http::HeaderMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) const HEADER: &str = "x-tsz-next-sentence-review-items";
const REVIEW_RULES: &str = "example-review-v1";
const LEGACY_MODEL: &str = "opencode/opencode/deepseek-v4.1-flash-free";
pub(super) const RECOVER_HEADER: &str = "x-tsz-example-review-recover";

pub(super) fn required(state: &AppState) -> bool {
    state.lexicon_next_example_review_required || super::assistant_tasks::enabled(state)
}

pub(super) fn negotiated(headers: &HeaderMap) -> bool {
    headers.get(HEADER).is_some_and(|value| value == "v1")
}

fn hash(value: Value) -> String {
    Sha256::digest(value.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn conflict() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "例句或词义已变化，请重新检查发布",
    )
}

pub(super) struct Check {
    key: String,
    family: String,
    inherits: Option<Uuid>,
    version: String,
    legacy_versions: [String; 2],
    body: Value,
    sense: Uuid,
    sentence: Uuid,
    variant: Uuid,
    locale: EntryAssistantLocale,
    translation: Option<Uuid>,
}

impl Check {
    fn matches_version(&self, version: &str) -> bool {
        self.version == version || self.legacy_versions.iter().any(|legacy| legacy == version)
    }

    fn issue(&self, field: &str, message: &str) -> NextPublicationIssue {
        let mut issue =
            NextPublicationIssue::new(self.translation.unwrap_or(self.variant), field, message);
        issue.sense_id = Some(self.sense);
        issue.sentence_id = Some(self.sentence);
        issue.variant_id = Some(self.variant);
        issue.target_locale = Some(self.locale);
        issue.translation_id = self.translation;
        issue
    }
}

fn checks(entry: &NextEntry, sentences: &[NextSentence]) -> BTreeMap<String, Check> {
    let draft = &entry.draft;
    let medium = entry.medium_locale.as_deref().unwrap_or("zh-Hans");
    let references: Vec<_> = entry
        .creation_detection
        .iter()
        .flat_map(|value| &value.matches)
        .take(4)
        .map(|row| {
            json!({
                "source": row.source_name.chars().take(120).collect::<String>(),
                "source_version": row.source_version.chars().take(120).collect::<String>(),
                "glosses": row.glosses.iter().filter(|text| !text.trim().is_empty()).take(3)
                    .map(|text| text.chars().take(300).collect::<String>()).collect::<Vec<_>>()
            })
        })
        .collect();
    let by_id: BTreeMap<_, _> = sentences.iter().map(|row| (row.id, row)).collect();
    let mut output = BTreeMap::new();
    for sense in &draft.senses {
        for id in sense.sentence_ids.iter().flatten() {
            let Some(sentence) = by_id.get(id) else {
                continue;
            };
            for variant in &sentence.draft.variants {
                let locale = match variant.locale.as_str() {
                    "en-GB" => EntryAssistantLocale::BritishEnglish,
                    "en-US" => EntryAssistantLocale::AmericanEnglish,
                    _ => continue,
                };
                if variant.content.text().trim().is_empty() {
                    continue;
                }
                let common = json!({"headword":draft.headword,"target_locale":variant.locale,"medium_locale":medium,"example":variant.content.text()});
                let mut add =
                    |translation: Option<Uuid>, body: Value, full_meanings: Option<&str>| {
                        let key = hash(json!([sense.id, id, variant.id, translation]));
                        let family = hash(json!([sense.id, id, variant.id, translation.is_some()]));
                        let version = hash(json!([REVIEW_RULES, body, full_meanings]));
                        let legacy_versions = [LEGACY_MODEL, example_review_agent::PROFILE]
                            .map(|model| hash(json!([REVIEW_RULES, model, body, full_meanings])));
                        output.insert(
                            key.clone(),
                            Check {
                                key,
                                family,
                                inherits: None,
                                version,
                                legacy_versions,
                                body,
                                sense: sense.id,
                                sentence: *id,
                                variant: variant.id,
                                locale,
                                translation,
                            },
                        );
                    };
                let meanings: Vec<_> = sense
                    .definitions
                    .iter()
                    .filter(|d| {
                        matches!(d.locale.as_str(), "en")
                            || d.locale == variant.locale
                            || d.locale == medium
                    })
                    .map(|d| d.text.as_str())
                    .chain(
                        sense
                            .equivalents
                            .iter()
                            .filter(|v| v.locale == medium)
                            .map(|v| v.text.as_str()),
                    )
                    .filter(|text| !text.trim().is_empty())
                    .collect();
                // Limit the model context, not the inputs to version invalidation.
                let full_meanings = hash(json!(meanings));
                let mut usage = common.clone();
                usage["kind"] = json!("usage");
                usage["meanings"] = json!(&meanings[..meanings.len().min(8)]);
                if !references.is_empty() {
                    usage["references"] = json!(references);
                }
                if let Some(pos) = &sense.part_of_speech {
                    usage["part_of_speech"] = json!(pos);
                }
                add(None, usage, Some(&full_meanings));
                for row in &variant.translations {
                    if row.locale != medium || row.content.text().trim().is_empty() {
                        continue;
                    }
                    let mut translation = common.clone();
                    translation["kind"] = json!("translation");
                    translation["translation"] = json!(row.content.text());
                    add(Some(row.id), translation, None);
                }
            }
        }
    }
    output
}

#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    item_key: String,
    family_key: String,
    superseded: bool,
    checked_version: String,
    verdict: String,
    needs_confirmation: bool,
    confirmed_version: Option<String>,
}

#[derive(Default)]
pub(super) struct Review {
    pub pending: Vec<Check>,
    pub settled: Vec<Check>,
    pub issues: Vec<NextPublicationIssue>,
    pub evidence: Vec<(String, String, bool)>,
}

pub(super) async fn inspect(
    conn: &mut PgConnection,
    entry: &NextEntry,
    sentences: &[NextSentence],
) -> Result<Review, AppError> {
    let current = checks(entry, sentences);
    let entry = entry.id;
    let mut review = Review::default();
    if current.is_empty() {
        return Ok(review);
    }
    let keys: Vec<_> = current.keys().cloned().collect();
    let families: Vec<_> = current
        .values()
        .filter(|row| row.translation.is_some())
        .map(|row| row.family.clone())
        .collect();
    let stored: BTreeMap<_, _> = sqlx::query_as::<_,Stored>(
        "SELECT id,item_key,family_key,superseded,checked_version,verdict,needs_confirmation,confirmed_version
         FROM lexicon_next.example_review_items WHERE entry_id=$1
         AND (item_key=ANY($2) OR (family_key=ANY($3) AND needs_confirmation AND NOT superseded))",
    ).bind(entry).bind(&keys).bind(&families).fetch_all(conn).await.map_err(AppError::internal)?
        .into_iter().map(|row|(row.item_key.clone(),row)).collect();
    let mut replaced = BTreeMap::<&str, Vec<Uuid>>::new();
    for row in stored.values().filter(|row| {
        row.needs_confirmation && !row.superseded && !current.contains_key(&row.item_key)
    }) {
        replaced.entry(&row.family_key).or_default().push(row.id);
    }
    for (key, mut check) in current {
        let Some(row) = stored
            .get(&key)
            .filter(|row| check.matches_version(&row.checked_version))
        else {
            if check.translation.is_some()
                && stored.get(&key).is_none_or(|row| !row.needs_confirmation)
            {
                // Changed translations can inherit a dispute. An item that already
                // needs confirmation must leave the replacement obligation available.
                check.inherits = replaced.get_mut(check.family.as_str()).and_then(Vec::pop);
            }
            review.pending.push(check);
            continue;
        };
        let accepted =
            !row.needs_confirmation || row.confirmed_version.as_ref() == Some(&row.checked_version);
        review
            .evidence
            .push((key, row.checked_version.clone(), accepted));
        if !accepted {
            let (field, what) = if check.translation.is_some() {
                ("sentence_translation_review", "例句译文")
            } else {
                ("sentence_usage_review", "例句用法")
            };
            let message = match row.verdict.as_str() {
                "mismatch" => format!("{what}可能不准确，请核对并确认"),
                "unclear" => format!("无法确定{what}，请核对并确认"),
                _ => format!("{what}已重新检查，请核对当前内容并确认"),
            };
            let mut issue = check.issue(field, &message);
            issue.review_item_id = Some(row.id);
            issue.content_version = Some(row.checked_version.clone());
            review.issues.push(issue);
        }
        review.settled.push(check);
    }
    if !review.pending.is_empty() {
        review.issues.push(NextPublicationIssue::new(
            entry,
            "sentence_review_pending",
            "例句语义检查尚未完成，请执行发布检查",
        ));
    }
    Ok(review)
}

pub(super) async fn claim(conn: &mut PgConnection, entry: Uuid) -> Result<Option<Uuid>, AppError> {
    sqlx::query_scalar("INSERT INTO lexicon_next.example_review_leases(entry_id,claim_id,expires_at) VALUES($1,$2,clock_timestamp()+interval '90 seconds')
        ON CONFLICT(entry_id) DO UPDATE SET claim_id=EXCLUDED.claim_id,expires_at=EXCLUDED.expires_at
        WHERE lexicon_next.example_review_leases.expires_at<=clock_timestamp() RETURNING claim_id")
        .bind(entry).bind(Uuid::now_v7()).fetch_optional(conn).await.map_err(AppError::internal)
}

async fn release(conn: &mut PgConnection, entry: Uuid, claim_id: Uuid) -> Result<bool, AppError> {
    let count = sqlx::query(
        "DELETE FROM lexicon_next.example_review_leases WHERE entry_id=$1 AND claim_id=$2",
    )
    .bind(entry)
    .bind(claim_id)
    .execute(conn)
    .await
    .map_err(AppError::internal)?
    .rows_affected();
    Ok(count == 1)
}

pub(super) async fn abandon(state: &AppState, entry: Uuid, claim_id: Uuid) -> Result<(), AppError> {
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    release(&mut conn, entry, claim_id).await?;
    Ok(())
}

fn project(check: &Check) -> Option<Item> {
    let mut content = check.body.clone();
    // Keep complete terms, translations and examples. Bound only auxiliary context.
    if content.to_string().len() > 24 * 1024 {
        content.as_object_mut()?.remove("references");
        while content.to_string().len() > 24 * 1024 {
            let Some(meanings) = content.get_mut("meanings").and_then(Value::as_array_mut) else {
                break;
            };
            if meanings.len() <= 1 {
                break;
            }
            meanings.pop();
        }
    }
    let item = Item {
        review_key: hash(json!(["tsz-example-review-item-v2", check.key, content])),
        content,
    };
    (serde_json::to_string(&item).ok()?.len() + 16 <= example_review_agent::BATCH_BODY_LIMIT)
        .then_some(item)
}

pub(super) struct ReviewDiagnostic {
    key: String,
    version: String,
    issue: NextPublicationIssue,
    other_window_members: Vec<(String, String)>,
}

impl Check {
    fn diagnostic(&self, field: &str, message: &str) -> ReviewDiagnostic {
        ReviewDiagnostic {
            key: self.key.clone(),
            version: self.version.clone(),
            issue: self.issue(field, message),
            other_window_members: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct Evaluation {
    checks: Vec<(Check, Verdict, String)>,
    issues: Vec<ReviewDiagnostic>,
    pub(super) after_save_error: Option<AppError>,
}

fn review_batch(
    pending: Vec<Check>,
    recovery: Option<&Recover>,
) -> (Vec<Check>, Vec<Item>, Vec<ReviewDiagnostic>) {
    let mut selected = Vec::new();
    let mut items = Vec::new();
    let mut issues = Vec::new();
    let mut bytes = 16;
    for check in pending {
        let Some(item) = project(&check) else {
            if recovery.is_none() {
                issues.push(check.diagnostic(
                    "sentence_review_input_limit",
                    "例句复核单项超出输入上限，请缩短必要内容",
                ));
            }
            continue;
        };
        if recovery.is_some_and(|recover| recover.review_key != item.review_key) {
            continue;
        }
        let next = bytes
            + usize::from(!items.is_empty())
            + serde_json::to_string(&item)
                .expect("review item serializable")
                .len();
        if items.len() == example_review_agent::BATCH_SIZE
            || next > example_review_agent::BATCH_BODY_LIMIT
        {
            issues.push(check.diagnostic("sentence_review_queued", "本批已满，尚有新例句等待检查"));
            break;
        }
        bytes = next;
        selected.push(check);
        items.push(item);
    }
    (selected, items, issues)
}

pub(super) fn recovery(headers: &HeaderMap) -> Result<Option<Recover>, AppError> {
    let Some(value) = headers.get(RECOVER_HEADER) else {
        return Ok(None);
    };
    let (key, id) = value
        .to_str()
        .ok()
        .and_then(|s| s.split_once(':'))
        .ok_or_else(conflict)?;
    if key.len() != 64
        || !key
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
    {
        return Err(conflict());
    }
    let attempt_id = Uuid::parse_str(id).map_err(|_| conflict())?;
    Ok(Some(Recover {
        review_key: key.to_owned(),
        attempt_id,
    }))
}

fn settlement_pending(outcome: &Outcome) -> bool {
    matches!(
        outcome.state,
        ReviewState::Dispatching | ReviewState::NotSent
    ) && outcome.attempt_id.is_some()
        && outcome.reason.as_deref() == Some("example_review_settlement_pending")
}

fn diagnostic(check: &Check, key: &str, outcome: &Outcome) -> Option<ReviewDiagnostic> {
    let (field, message) = match outcome.state {
        ReviewState::Succeeded => return None,
        ReviewState::Dispatching => ("sentence_review_pending", "例句检查仍在进行".to_owned()),
        ReviewState::NotSent if settlement_pending(outcome) => {
            ("sentence_review_pending", "例句检查仍在结算".to_owned())
        }
        ReviewState::NotSent
            if outcome.reason.as_deref() == Some("entry_assistant_input_limit") =>
        {
            (
                "sentence_review_input_limit",
                "例句复核单项超出输入上限，请缩短必要内容".to_owned(),
            )
        }
        ReviewState::NotSent if outcome.reason.is_none() => {
            ("sentence_review_pending", "例句正在等待检查".to_owned())
        }
        ReviewState::NotSent | ReviewState::FailedUnbilled if outcome.recoverable => {
            let attempt = outcome.attempt_id.expect("validated recovery reference");
            (
                "sentence_review_recoverable",
                format!("未发生供应商计费，可显式恢复（{key}:{attempt}）"),
            )
        }
        ReviewState::NotSent | ReviewState::FailedUnbilled => (
            "sentence_review_failed",
            "例句复核未派发，当前版本不能再次恢复".to_owned(),
        ),
        ReviewState::Unknown => (
            "sentence_review_unknown",
            "复核结果未知，未重复调用模型，请核对调用回执".to_owned(),
        ),
        ReviewState::FailedObserved => (
            "sentence_review_failed",
            "模型未返回可用的判定，本版本不会自动再次付费检查".to_owned(),
        ),
    };
    Some(check.diagnostic(field, &message))
}

fn apply_outcome(evaluation: &mut Evaluation, check: Check, outcome: Outcome) {
    if outcome.state == ReviewState::Succeeded {
        evaluation.checks.push((
            check,
            outcome.verdict.expect("validated"),
            outcome.reported_model.expect("validated"),
        ));
    } else if let Some(issue) = diagnostic(&check, &outcome.review_key, &outcome) {
        evaluation.issues.push(issue);
    }
}

async fn statuses(
    state: &AppState,
    checks: &[Check],
    test_run: Option<&str>,
) -> Result<BTreeMap<String, Outcome>, AppError> {
    let keys: Vec<_> = checks
        .iter()
        .filter_map(project)
        .map(|item| item.review_key)
        .collect();
    example_review_agent::statuses(state, &keys, test_run).await
}

async fn window_statuses(
    state: &AppState,
    checks: &[Check],
    test_run: Option<&str>,
    deadline: tokio::time::Instant,
) -> Result<BTreeMap<String, Outcome>, AppError> {
    if tokio::time::Instant::now() >= deadline {
        return Err(example_review_agent::unavailable());
    }
    tokio::time::timeout_at(deadline, statuses(state, checks, test_run))
        .await
        .map_err(|_| example_review_agent::unavailable())?
}

fn status_deadline(work_until: Option<tokio::time::Instant>) -> tokio::time::Instant {
    let limit = tokio::time::Instant::now() + example_review_agent::STATUS_TIMEOUT;
    work_until.map_or(limit, |end| end.min(limit))
}

pub(super) async fn poll(
    state: &AppState,
    pending: &[Check],
    test_run: Option<&str>,
    work_until: Option<tokio::time::Instant>,
) -> Vec<ReviewDiagnostic> {
    let deadline = status_deadline(work_until);
    let mut issues = Vec::new();
    for window in pending.chunks(example_review_agent::STATUS_BATCH_SIZE) {
        match window_statuses(state, window, test_run, deadline).await {
            Ok(known) => issues.extend(window.iter().filter_map(|check| {
                let item = project(check)?;
                diagnostic(check, &item.review_key, known.get(&item.review_key)?)
            })),
            Err(_) => {
                let mut requested = window.iter().filter(|check| project(check).is_some());
                if let Some(first) = requested.next() {
                    let mut issue = first.diagnostic(
                        "sentence_review_status_unavailable",
                        "部分例句复核状态未能刷新，请稍后重试",
                    );
                    // The warning belongs to the window, even if its display anchor changes.
                    issue.other_window_members = requested
                        .map(|check| (check.key.clone(), check.version.clone()))
                        .collect();
                    issues.push(issue);
                }
            }
        }
    }
    issues
}

pub(super) fn current_issues(
    issues: Vec<ReviewDiagnostic>,
    pending: &[Check],
    precise: bool,
) -> Vec<NextPublicationIssue> {
    if issues.is_empty() {
        return Vec::new();
    }
    let pending: BTreeMap<_, _> = pending
        .iter()
        .map(|check| (check.key.as_str(), check))
        .collect();
    let matching = |key: &str, version: &str| {
        pending
            .get(key)
            .copied()
            .filter(|check| check.version == version)
    };
    issues
        .into_iter()
        .filter_map(|item| {
            if matching(&item.key, &item.version).is_some() {
                return Some(item.issue);
            }
            let anchor = item
                .other_window_members
                .iter()
                .find_map(|(key, version)| matching(key, version))?;
            Some(anchor.issue(&item.issue.field, &item.issue.message))
        })
        .map(|issue| {
            if precise {
                issue
            } else {
                NextPublicationIssue::new(issue.node_id, &issue.field, &issue.message)
            }
        })
        .collect()
}

async fn next_batch(
    state: &AppState,
    pending: Vec<Check>,
    test_run: Option<&str>,
    work_until: Option<tokio::time::Instant>,
    evaluation: &mut Evaluation,
) -> Result<(Vec<Check>, Vec<Item>), AppError> {
    let mut selected = Vec::new();
    let mut items = Vec::new();
    let mut remaining = pending.into_iter().peekable();
    let deadline = status_deadline(work_until);
    let mut error = None;
    while remaining.peek().is_some() {
        let window: Vec<_> = remaining
            .by_ref()
            .take(example_review_agent::STATUS_BATCH_SIZE)
            .collect();
        let mut known = match window_statuses(state, &window, test_run, deadline).await {
            Ok(known) => known,
            Err(failure) => {
                error = Some(failure);
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                continue;
            }
        };
        // Only a successful status read can authorize a key missing from its reply.
        for check in window {
            let found = project(&check).and_then(|item| known.remove(&item.review_key));
            match found {
                Some(outcome) if settlement_pending(&outcome) => selected.push(check),
                Some(outcome)
                    if outcome.state != ReviewState::NotSent
                        || outcome.attempt_id.is_some()
                        || outcome.reason.is_some() =>
                {
                    apply_outcome(evaluation, check, outcome);
                }
                _ => selected.push(check),
            }
        }
        let issues;
        (selected, items, issues) = review_batch(selected, None);
        let full = issues
            .iter()
            .any(|issue| issue.issue.field == "sentence_review_queued");
        evaluation.issues.extend(issues);
        if full {
            break;
        }
        if items.len() == example_review_agent::BATCH_SIZE {
            if let Some(check) = remaining.peek() {
                evaluation.issues.push(
                    check.diagnostic("sentence_review_queued", "本批已满，尚有新例句等待检查"),
                );
            }
            break;
        }
    }
    if items.is_empty()
        && let Some(error) = error
    {
        if evaluation.checks.is_empty() {
            return Err(error);
        }
        // Persist the already validated verdicts, then surface the status failure.
        evaluation.after_save_error = Some(error);
    }
    Ok((selected, items))
}

pub(super) async fn evaluate(
    state: &AppState,
    pending: Vec<Check>,
    recovery: Option<&Recover>,
    test_run: Option<&str>,
    work_until: Option<tokio::time::Instant>,
) -> Result<Evaluation, AppError> {
    let mut evaluation = Evaluation::default();
    let (pending, items) = if recovery.is_some() {
        let (pending, items, issues) = review_batch(pending, recovery);
        evaluation.issues.extend(issues);
        (pending, items)
    } else {
        next_batch(state, pending, test_run, work_until, &mut evaluation).await?
    };
    if items.is_empty() {
        return if recovery.is_some() {
            Err(conflict())
        } else {
            Ok(evaluation)
        };
    }
    let mut digest = Sha256::new();
    digest.update("tsz-example-review-batch-v2\n");
    digest.update(example_review_agent::PROFILE);
    for item in &items {
        digest.update(b"\n");
        digest.update(&item.review_key);
    }
    let batch_key = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    // Do not launch a paid attempt (including recovery) if it may be cut
    // short by this request. Still commit any verified status results below.
    let outcome = if work_until.is_some_and(|end| {
        end.saturating_duration_since(tokio::time::Instant::now())
            < example_review_agent::REVIEW_TIMEOUT
    }) {
        Err(example_review_agent::unavailable())
    } else {
        example_review_agent::review(state, &batch_key, &items, recovery, test_run).await
    };
    match outcome {
        Ok(outcomes) => {
            for (check, outcome) in pending.into_iter().zip(outcomes) {
                apply_outcome(&mut evaluation, check, outcome);
            }
        }
        // The status read independently validated these checks. Save them under
        // the original lease before returning the separate write error.
        Err(error) if !evaluation.checks.is_empty() => evaluation.after_save_error = Some(error),
        Err(error) => return Err(error),
    }
    Ok(evaluation)
}

pub(super) async fn save(
    conn: &mut PgConnection,
    entry: Uuid,
    claim_id: Uuid,
    pending: &[Check],
    evaluation: Evaluation,
) -> Result<Option<Vec<ReviewDiagnostic>>, AppError> {
    let valid: Option<bool> = sqlx::query_scalar("DELETE FROM lexicon_next.example_review_leases WHERE entry_id=$1 AND claim_id=$2 RETURNING expires_at>clock_timestamp()")
        .bind(entry).bind(claim_id).fetch_optional(&mut *conn).await.map_err(AppError::internal)?;
    if valid != Some(true) {
        return Ok(None);
    }
    // Only the current draft can tell us which confirmations a replacement
    // translation inherits. A late verdict cannot overwrite a settled item.
    let mut current: BTreeMap<_, _> = pending
        .iter()
        .map(|check| (check.key.as_str(), check))
        .collect();
    let mut rows = Vec::new();
    let mut inherited = Vec::new();
    for (submitted, verdict, model) in evaluation.checks {
        let Some(check) = current
            .remove(submitted.key.as_str())
            .filter(|check| check.version == submitted.version)
        else {
            continue;
        };
        rows.push(json!({
            "id":Uuid::now_v7(), "item_key":check.key, "family_key":check.family,
            "checked_version":check.version, "verdict":verdict.code(), "model":model,
            "needs_confirmation":check.inherits.is_some() || !matches!(verdict, Verdict::Consistent),
        }));
        if let Some(previous) = check.inherits {
            inherited.push(previous);
        }
    }
    if !rows.is_empty() {
        sqlx::query(
            "INSERT INTO lexicon_next.example_review_items AS saved
                (id,entry_id,item_key,family_key,checked_version,verdict,needs_confirmation,model)
             SELECT id,$1,item_key,family_key,checked_version,verdict,needs_confirmation,model
             FROM jsonb_to_recordset($2) AS r(id uuid,item_key text,family_key text,
                checked_version text,verdict text,needs_confirmation boolean,model text)
             ON CONFLICT(entry_id,item_key) DO UPDATE SET checked_version=EXCLUDED.checked_version,
                verdict=EXCLUDED.verdict,model=EXCLUDED.model,confirmed_version=NULL,superseded=false,
                needs_confirmation=saved.needs_confirmation OR EXCLUDED.needs_confirmation",
        )
        .bind(entry).bind(sqlx::types::Json(rows))
        .execute(&mut *conn).await.map_err(AppError::internal)?;
    }
    if !inherited.is_empty() {
        sqlx::query("UPDATE lexicon_next.example_review_items SET superseded=true WHERE entry_id=$1 AND id=ANY($2)")
            .bind(entry).bind(&inherited).execute(conn).await.map_err(AppError::internal)?;
    }
    Ok(Some(evaluation.issues))
}

async fn confirmation_scope(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    auth: &AdminAuth,
    entry: Uuid,
) -> Result<(i64, i64, String), AppError> {
    permissions::lock_session(tx, auth, "words.edit").await?;
    let access = permissions::lock(tx, auth.subject).await?;
    super::repository::lock_list_writers(tx).await?;
    let (owner, revision, lifecycle, status): (Uuid, i64, i64, String) = sqlx::query_as(
        "SELECT owner_id,revision,lifecycle_revision,status FROM lexicon_next.entries WHERE id=$1 FOR UPDATE",
    )
    .bind(entry)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("entry not found"))?;
    access.require_owned_action("words.edit", owner)?;
    access.require("sentences.access")?;
    Ok((revision, lifecycle, status))
}

pub(super) async fn confirmable(
    state: &AppState,
    auth: &AdminAuth,
    entry: Uuid,
    expected_revision: i64,
    expected_lifecycle: i64,
    headers: &HeaderMap,
) -> Result<Vec<NextPublicationIssue>, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let (revision, lifecycle, status) = confirmation_scope(&mut tx, auth, entry).await?;
    if revision != expected_revision || lifecycle != expected_lifecycle || status == "archived" {
        return Err(conflict());
    }
    let (_, run) = test_resources::scoped_write(state, headers, auth.subject)?;
    let registered = test_resources::entry_run(&mut tx, entry).await?;
    test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
    if let Some(run) = run.as_deref() {
        test_resources::lock_registered_run(&mut tx, auth.subject, run).await?;
    }
    let draft = super::repository::get_on(&mut tx, entry).await?;
    super::sentence_drafts::lock_resources(&mut tx, &draft.draft).await?;
    let resources = super::sentence_drafts::resources(&mut tx, &draft.draft).await?;
    let issues = inspect(&mut tx, &draft, &resources).await?.issues;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(issues
        .into_iter()
        .filter(|issue| issue.review_item_id.is_some() && issue.content_version.is_some())
        .collect())
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries/{id}/review-items/{review_item_id}/confirm",
    tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("id"=Uuid,Path),("review_item_id"=Uuid,Path)),
    request_body=EntryAssistantConfirm, responses((status=200,body=EntryAssistantConfirmed),(status=401),(status=403),(status=404),(status=409),(status=422),(status=503)))]
pub async fn confirm(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath((entry, id)): ApiPath<(Uuid, Uuid)>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<EntryAssistantConfirm>,
) -> Result<Json<EntryAssistantConfirmed>, AppError> {
    if !required(&state) {
        return Err(AppError::unavailable(
            ErrorCode::ServiceUnavailable,
            "例句复核尚未启用",
        ));
    }
    if input.request_id.is_nil()
        || input.base_revision < 1
        || input.content_version.len() != 64
        || !input.content_version.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(super::language::invalid());
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let (revision, _, status) = confirmation_scope(&mut tx, &auth, entry).await?;
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let registered = test_resources::entry_run(&mut tx, entry).await?;
    test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
    if let Some(run) = run.as_deref() {
        test_resources::lock_run(&mut tx, auth.subject, run).await?;
    }
    if revision != input.base_revision || status == "archived" {
        return Err(conflict());
    }
    let stored:Stored=sqlx::query_as("SELECT id,item_key,family_key,superseded,checked_version,verdict,needs_confirmation,confirmed_version FROM lexicon_next.example_review_items WHERE entry_id=$1 AND id=$2")
        .bind(entry).bind(id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(||AppError::not_found("review item not found"))?;
    let draft = super::repository::get_on(&mut tx, entry).await?;
    super::sentence_drafts::lock_resources(&mut tx, &draft.draft).await?;
    let resources = super::sentence_drafts::resources(&mut tx, &draft.draft).await?;
    let current = checks(&draft, &resources);
    if !stored.needs_confirmation
        || stored.checked_version != input.content_version
        || current
            .get(&stored.item_key)
            .is_none_or(|check| !check.matches_version(&input.content_version))
    {
        return Err(conflict());
    }
    let old: (Uuid,i64,String) = sqlx::query_as("INSERT INTO lexicon_next.example_review_confirmations AS c(actor_id,request_id,item_id,base_revision,content_version)
      VALUES($1,$2,$3,$4,$5) ON CONFLICT(actor_id,request_id) DO UPDATE SET request_id=c.request_id RETURNING item_id,base_revision,content_version")
        .bind(auth.subject).bind(input.request_id).bind(id).bind(input.base_revision).bind(&input.content_version).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    if old.0 != id || old.1 != input.base_revision || old.2 != input.content_version {
        return Err(AppError::conflict(
            ErrorCode::IdempotencyConflict,
            None,
            "请求标识已用于另一项确认",
        ));
    }
    let confirmed = sqlx::query("UPDATE lexicon_next.example_review_items SET confirmed_version=$2 WHERE id=$1 AND confirmed_version IS DISTINCT FROM $2")
        .bind(id).bind(&input.content_version).execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected();
    if confirmed > 0 && super::assistant_tasks::enabled(&state) {
        super::assistant_tasks::wake_after_confirmation(&mut tx, entry, input.base_revision)
            .await?;
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(EntryAssistantConfirmed {
        review_item_id: id,
        content_version: input.content_version,
        confirmed: true,
    }))
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn check(text: String) -> Check {
        Check {
            key: Uuid::now_v7().to_string(),
            family: "family".into(),
            inherits: None,
            version: "v1".into(),
            legacy_versions: ["old".into(), "direct".into()],
            body: json!({"translation": text}),
            sense: Uuid::nil(),
            sentence: Uuid::nil(),
            variant: Uuid::nil(),
            locale: EntryAssistantLocale::BritishEnglish,
            translation: None,
        }
    }

    #[test]
    fn large_chinese_batch_sends_a_bounded_prefix() {
        let pending = (0..12).map(|_| check("译".repeat(2000))).collect();
        let (selected, items, issues) = review_batch(pending, None);
        assert_eq!(selected.len(), 10);
        assert_eq!(issues[0].issue.field, "sentence_review_queued");
        assert!(
            json!({"items": items}).to_string().len() <= example_review_agent::BATCH_BODY_LIMIT
        );
    }

    #[test]
    fn oversize_item_does_not_block_other_items() {
        let (selected, items, issues) = review_batch(
            vec![check("译".repeat(25_000)), check("normal".into())],
            None,
        );
        assert_eq!(selected.len(), 1);
        assert_eq!(items[0].content["translation"], "normal");
        assert_eq!(issues[0].issue.field, "sentence_review_input_limit");
        assert_eq!(issues[0].issue.sentence_id, Some(Uuid::nil()));
    }

    #[test]
    fn payment_key_does_not_include_business_version_or_trimmed_material() {
        let mut check = check("normal".into());
        check.body["meanings"] = json!(["词".repeat(5000), "义".repeat(5000), "removed"]);
        let item = project(&check).unwrap();
        check.version = "new content version".into();
        check.body["meanings"][2] = json!("removed but edited");
        assert_eq!(project(&check).unwrap().review_key, item.review_key);
        assert!(check.matches_version("old"));
        assert!(!check.matches_version("stale"));
    }

    #[tokio::test]
    async fn preview_replays_only_inflight_items_with_persisted_settlement() {
        let pending = vec![
            check("settling dispatch".into()),
            check("settling unsent".into()),
            check("still in flight".into()),
            check("marker without attempt".into()),
        ];
        let settling = project(&pending[0]).unwrap().review_key;
        let unsent = project(&pending[1]).unwrap().review_key;
        let active = project(&pending[2]).unwrap().review_key;
        let no_attempt = project(&pending[3]).unwrap().review_key;
        let attempt_id = Uuid::now_v7();
        let known = json!([
            {"review_key": settling, "state":"dispatching", "attempt_id":attempt_id, "reason":"example_review_settlement_pending"},
            {"review_key": unsent, "state":"not_sent", "attempt_id":attempt_id, "reason":"example_review_settlement_pending"},
            {"review_key": active, "state":"dispatching", "attempt_id":Uuid::now_v7()},
            {"review_key": no_attempt, "state":"not_sent", "reason":"example_review_settlement_pending"}
        ]);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = calls.clone();
        let upstream = axum::Router::new()
            .route("/v2/lexicon/entry-assistant/direct/review-status-v2", axum::routing::post(move || {
                let known = known.clone();
                async move { ([ ("x-tsz-entry-assistant-profile", "deepseek-api-v1") ], Json(json!({"items":known}))) }
            }))
            .route("/v2/lexicon/entry-assistant/direct/review-examples-v2", axum::routing::post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let settling = settling.clone();
                let unsent = unsent.clone();
                let observed = observed.clone();
                async move {
                    observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let items = body["items"].as_array().unwrap();
                    assert_eq!(items.len(), 2);
                    assert_eq!(items[0]["review_key"], settling);
                    assert_eq!(items[1]["review_key"], unsent);
                    assert_eq!(body["recover"], json!([]));
                    ([ ("x-tsz-entry-assistant-profile", "deepseek-api-v1") ], Json(json!({
                        "profile":"deepseek-api-v1", "batch_key":headers["x-tsz-review-batch"].to_str().unwrap(),
                        "items":[{"review_key":settling,"attempt_id":attempt_id,"state":"succeeded","verdict":"consistent","reported_model":"deepseek-flash"},
                            {"review_key":unsent,"attempt_id":attempt_id,"state":"not_sent","reason":"example_review_not_sent","recoverable":true}]
                    })))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let pool = sqlx::PgPool::connect_lazy("postgres://127.0.0.1/unused").unwrap();
        let mut state = AppState::for_test(pool);
        state.vocabulary_agent = Some(std::sync::Arc::new(
            crate::question_bank::worker::AgentConfig {
                base_url: format!("http://{address}"),
                outbound_token: "test-token".repeat(4),
                client: reqwest::Client::new(),
            },
        ));
        assert_eq!(poll(&state, &pending, None, None).await.len(), 4);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let result = evaluate(&state, pending, None, None, None).await.unwrap();
        assert_eq!(result.checks.len(), 1);
        assert_eq!(result.issues.len(), 3);
        assert_eq!(result.issues[0].issue.field, "sentence_review_pending");
        assert_eq!(result.issues[1].issue.field, "sentence_review_failed");
        assert_eq!(result.issues[2].issue.field, "sentence_review_recoverable");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        task.abort();
    }

    #[tokio::test]
    async fn preview_submits_a_known_batch_without_waiting_for_later_status_shards() {
        use axum::response::IntoResponse;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        for write_fails in [false, true] {
            let pending: Vec<_> = (0..257)
                .map(|i| check(format!("translation {i}")))
                .collect();
            let first_key = project(&pending[0]).unwrap().review_key;
            let later_key = project(&pending[256]).unwrap().review_key;
            let status_calls = Arc::new(AtomicUsize::new(0));
            let observed = status_calls.clone();
            let upstream = axum::Router::new()
            .route("/v2/lexicon/entry-assistant/direct/review-status-v2", axum::routing::post(move |Json(body): Json<Value>| {
                let observed = observed.clone();
                let first_key = first_key.clone();
                let later_key = later_key.clone();
                async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    let keys = body["keys"].as_array().unwrap();
                    if keys[0] == later_key {
                        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    assert_eq!(keys.len(), 256);
                    ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], Json(json!({"items":[
                        {"review_key":first_key,"state":"succeeded","attempt_id":Uuid::now_v7(),"verdict":"consistent","reported_model":"deepseek-flash"}
                    ]}))).into_response()
                }
            }))
            .route("/v2/lexicon/entry-assistant/direct/review-examples-v2", axum::routing::post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
                if write_fails {
                    return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let items = body["items"].as_array().unwrap();
                assert_eq!(items.len(), 12);
                assert_eq!(items[0]["content"]["translation"], "translation 1");
                assert_eq!(items[11]["content"]["translation"], "translation 12");
                let results: Vec<_> = items.iter().map(|item| json!({"review_key":item["review_key"],"state":"succeeded","attempt_id":Uuid::now_v7(),"verdict":"consistent","reported_model":"deepseek-flash"})).collect();
                ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], Json(json!({"profile":"deepseek-api-v1", "batch_key":headers["x-tsz-review-batch"].to_str().unwrap(), "items":results}))).into_response()
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server =
                tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
            let pool = sqlx::PgPool::connect_lazy("postgres://127.0.0.1/unused").unwrap();
            let mut state = AppState::for_test(pool);
            state.vocabulary_agent = Some(Arc::new(crate::question_bank::worker::AgentConfig {
                base_url: format!("http://{address}"),
                outbound_token: "test-token".into(),
                client: reqwest::Client::new(),
            }));
            let result = evaluate(&state, pending, None, None, None).await.unwrap();
            assert_eq!(result.checks.len(), if write_fails { 1 } else { 13 });
            assert_eq!(
                result.after_save_error.map(|error| error.status_code()),
                write_fails.then_some(axum::http::StatusCode::SERVICE_UNAVAILABLE)
            );
            assert_eq!(result.issues[0].issue.field, "sentence_review_queued");
            assert_eq!(status_calls.load(Ordering::SeqCst), 1);
            server.abort();
        }
    }

    async fn with_failed_status_window(
        known: Vec<serde_json::Value>,
    ) -> (AppState, tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
        use axum::response::IntoResponse;
        let writes = Arc::new(AtomicUsize::new(0));
        let observed = writes.clone();
        let upstream = axum::Router::new()
            .route(
                "/v2/lexicon/entry-assistant/direct/review-status-v2",
                axum::routing::post(move |Json(body): Json<Value>| {
                    let known = known.clone();
                    async move {
                        if body["keys"].as_array().unwrap().len()
                            == example_review_agent::STATUS_BATCH_SIZE
                        {
                            return (
                                [("x-tsz-entry-assistant-profile", "deepseek-api-v1")],
                                Json(json!({"items":known})),
                            )
                                .into_response();
                        }
                        axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
                    }
                }),
            )
            .route(
                "/v2/lexicon/entry-assistant/direct/review-examples-v2",
                axum::routing::post(move || {
                    observed.fetch_add(1, Ordering::SeqCst);
                    async { axum::http::StatusCode::SERVICE_UNAVAILABLE }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let pool = sqlx::PgPool::connect_lazy("postgres://127.0.0.1/unused").unwrap();
        let mut state = AppState::for_test(pool);
        state.vocabulary_agent = Some(std::sync::Arc::new(
            crate::question_bank::worker::AgentConfig {
                base_url: format!("http://{address}"),
                outbound_token: "fixture-service-token".repeat(2),
                client: reqwest::Client::new(),
            },
        ));
        (state, server, writes)
    }

    #[tokio::test]
    async fn limited_time_preserves_known_verdict_without_dispatching_new_items() {
        let pending: Vec<_> = (0..example_review_agent::STATUS_BATCH_SIZE)
            .map(|i| check(format!("translation {i}")))
            .collect();
        let known = json!({
            "review_key":project(&pending[0]).unwrap().review_key, "state":"succeeded",
            "attempt_id":Uuid::now_v7(),"verdict":"consistent","reported_model":"deepseek-flash"
        });
        let expected_key = pending[0].key.clone();
        let (state, server, writes) = with_failed_status_window(vec![known]).await;
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let evidence = evaluate(&state, pending, None, None, Some(end))
            .await
            .unwrap();
        assert_eq!(evidence.checks.len(), 1);
        assert_eq!(evidence.checks[0].0.key, expected_key);
        assert_eq!(
            evidence.after_save_error.unwrap().status_code(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[tokio::test]
    async fn preview_reports_status_failure_without_authorized_items() {
        for has_verdict in [false, true] {
            let pending: Vec<_> = (0..257)
                .map(|i| check(format!("translation {i}")))
                .collect();
            let mut known: Vec<_> = pending[..256].iter().map(|item| json!({
                "review_key":project(item).unwrap().review_key,"state":"dispatching","attempt_id":Uuid::now_v7(),
            })).collect();
            if has_verdict {
                known[0] = json!({"review_key":known[0]["review_key"],"state":"succeeded",
                    "attempt_id":Uuid::now_v7(),"verdict":"consistent","reported_model":"deepseek-flash"});
            }
            let (state, server, writes) = with_failed_status_window(known).await;
            let response = evaluate(&state, pending, None, None, None).await;
            if has_verdict {
                let evidence = response.unwrap();
                assert_eq!(evidence.checks.len(), 1);
                assert_eq!(
                    evidence.after_save_error.unwrap().status_code(),
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                );
            } else {
                assert_eq!(
                    response
                        .err()
                        .expect("failed status cannot be ordinary waiting")
                        .status_code(),
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                );
            }
            assert_eq!(writes.load(Ordering::SeqCst), 0);
            server.abort();
        }
    }

    #[tokio::test]
    async fn readonly_status_keeps_recovery_when_another_window_fails() {
        let pending: Vec<_> = (0..257)
            .map(|i| check(format!("translation {i}")))
            .collect();
        let key = project(&pending[0]).unwrap().review_key;
        let attempt = Uuid::now_v7();
        let (state, server, writes) = with_failed_status_window(vec![json!({
            "review_key":key,"state":"not_sent","attempt_id":attempt,"reason":"example_review_not_sent","recoverable":true,
        })]).await;
        let issues = poll(&state, &pending, None, None).await;
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].key, pending[0].key);
        assert_eq!(issues[0].issue.field, "sentence_review_recoverable");
        assert!(
            issues[0]
                .issue
                .message
                .contains(&format!("{key}:{attempt}"))
        );
        assert_eq!(issues[1].key, pending[256].key);
        assert_eq!(issues[1].issue.field, "sentence_review_status_unavailable");
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[tokio::test]
    async fn failed_window_stays_visible_while_any_member_matches_current_version() {
        let split = example_review_agent::STATUS_BATCH_SIZE;
        let (state, server, writes) = with_failed_status_window(Vec::new()).await;
        for changed in 0..=2 {
            let mut pending: Vec<_> = (0..split + 2)
                .map(|index| check(format!("translation {index}")))
                .collect();
            for check in &mut pending[split..] {
                check.variant = Uuid::now_v7();
            }
            let issues = poll(&state, &pending, None, None).await;
            // The status read failed for both items. A shared example can change
            // before the next prepare reloads these pending checks.
            for check in &mut pending[split..split + changed] {
                check.version = "edited after read".into();
            }
            let visible = current_issues(issues, &pending, true);
            if changed == 2 {
                assert!(visible.is_empty(), "no old item still matches");
            } else {
                assert_eq!(visible.len(), 1, "one warning per failed window");
                assert_eq!(visible[0].field, "sentence_review_status_unavailable");
                assert_eq!(visible[0].node_id, pending[split + changed].variant);
            }
        }
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[tokio::test]
    async fn fresh_item_is_sent_after_an_entire_terminal_status_shard() {
        let pending: Vec<_> = (0..257)
            .map(|i| check(format!("translation {i}")))
            .collect();
        let keys: Vec<_> = pending
            .iter()
            .map(|item| project(item).unwrap().review_key)
            .collect();
        let terminal: Vec<_> = keys[..256]
            .iter()
            .map(|key| json!({"review_key":key,"state":"failed_observed"}))
            .collect();
        let remaining = keys[256].clone();
        let upstream = axum::Router::new()
            .route("/v2/lexicon/entry-assistant/direct/review-status-v2", axum::routing::post(move |Json(body): Json<Value>| {
                let terminal = terminal.clone();
                async move {
                    let keys = body["keys"].as_array().unwrap();
                    let results: Vec<_> = terminal.into_iter().filter(|outcome| keys.contains(&outcome["review_key"])).collect();
                    ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], Json(json!({"items":results})))
                }
            }))
            .route("/v2/lexicon/entry-assistant/direct/review-examples-v2", axum::routing::post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let remaining = remaining.clone();
                async move {
                    let items = body["items"].as_array().unwrap();
                    assert_eq!(items.len(), 1);
                    assert_eq!(items[0]["review_key"], remaining);
                    ([("x-tsz-entry-assistant-profile", "deepseek-api-v1")], Json(json!({
                        "profile":"deepseek-api-v1", "batch_key":headers["x-tsz-review-batch"].to_str().unwrap(),
                        "items":[{"review_key":remaining,"state":"succeeded","verdict":"consistent","attempt_id":Uuid::now_v7(),"reported_model":"deepseek-flash"}]
                    })))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let pool = sqlx::PgPool::connect_lazy("postgres://127.0.0.1/unused").unwrap();
        let mut state = AppState::for_test(pool);
        state.vocabulary_agent = Some(std::sync::Arc::new(
            crate::question_bank::worker::AgentConfig {
                base_url: format!("http://{address}"),
                outbound_token: "unit-test".into(),
                client: reqwest::Client::new(),
            },
        ));
        let result = evaluate(&state, pending, None, None, None).await.unwrap();
        assert_eq!(result.checks.len(), 1);
        assert_eq!(result.issues.len(), 256);
        task.abort();
    }
}
