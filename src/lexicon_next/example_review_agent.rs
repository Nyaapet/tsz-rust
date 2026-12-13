//! One constrained batch over the authenticated direct Agent path.

use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

pub(super) const BATCH_SIZE: usize = 12;
pub(super) const STATUS_BATCH_SIZE: usize = 256;
pub(super) const REVIEW_TIMEOUT: Duration = Duration::from_secs(46);
pub(super) const STATUS_TIMEOUT: Duration = Duration::from_secs(10);
// Leave headroom in the 64 KiB Agent request budget for the review instruction.
pub(super) const BATCH_BODY_LIMIT: usize = 60 * 1024;
const BATCH_HEADER: &str = "x-tsz-review-batch";
pub(super) const PROFILE: &str = "deepseek-api-v1";
pub(super) const PROFILE_HEADER: &str = "x-tsz-entry-assistant-profile";

pub(super) fn has_profile(headers: &reqwest::header::HeaderMap) -> bool {
    let mut profiles = headers.get_all(PROFILE_HEADER).iter();
    profiles.next().is_some_and(|value| value == PROFILE) && profiles.next().is_none()
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    Consistent,
    Mismatch,
    Unclear,
}

impl Verdict {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Consistent => "consistent",
            Self::Mismatch => "mismatch",
            Self::Unclear => "unclear",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReviewState {
    NotSent,
    Dispatching,
    Unknown,
    FailedUnbilled,
    FailedObserved,
    Succeeded,
}

#[derive(Serialize)]
pub(super) struct Item {
    pub review_key: String,
    pub content: Value,
}

#[derive(Serialize)]
pub(super) struct Recover {
    pub review_key: String,
    pub attempt_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Outcome {
    pub review_key: String,
    pub state: ReviewState,
    pub attempt_id: Option<Uuid>,
    pub reason: Option<String>,
    #[serde(default)]
    pub recoverable: bool,
    pub verdict: Option<Verdict>,
    pub reported_model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    profile: String,
    batch_key: String,
    items: Vec<Outcome>,
}

pub(super) fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::ServiceUnavailable,
        "例句语义检查未完成，请重新检查",
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusResponse {
    items: Vec<Outcome>,
}

pub(super) async fn statuses(
    state: &AppState,
    keys: &[String],
    test_run: Option<&str>,
) -> Result<BTreeMap<String, Outcome>, AppError> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let agent = state.vocabulary_agent.as_ref().ok_or_else(unavailable)?;
    let load = async {
        let mut results = BTreeMap::new();
        for chunk in keys.chunks(STATUS_BATCH_SIZE) {
            let request = agent
                .client
                .post(format!(
                    "{}/v2/lexicon/entry-assistant/direct/review-status-v2",
                    agent.base_url
                ))
                .bearer_auth(&agent.outbound_token)
                .header(PROFILE_HEADER, PROFILE)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(json!({"keys":chunk}).to_string());
            let request = if let Some(run) = test_run {
                request.header("X-TSZ-Test-Run", run)
            } else {
                request
            };
            let mut response = request.send().await.map_err(|_| unavailable())?;
            if !response.status().is_success() || !has_profile(response.headers()) {
                return Err(unavailable());
            }
            let mut bytes = Vec::new();
            while let Some(part) = response.chunk().await.map_err(|_| unavailable())? {
                if bytes.len() + part.len() > 96 * 1024 {
                    return Err(unavailable());
                }
                bytes.extend_from_slice(&part);
            }
            let reply: StatusResponse =
                serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
            for outcome in reply.items {
                if !chunk.contains(&outcome.review_key)
                    || !valid_outcome(&outcome)
                    || results
                        .insert(outcome.review_key.clone(), outcome)
                        .is_some()
                {
                    return Err(unavailable());
                }
            }
        }
        Ok(results)
    };
    tokio::time::timeout(STATUS_TIMEOUT, load)
        .await
        .map_err(|_| unavailable())?
}

fn valid_outcome(outcome: &Outcome) -> bool {
    let valid = match outcome.state {
        ReviewState::Succeeded => {
            outcome.verdict.is_some()
                && outcome.attempt_id.is_some()
                && outcome
                    .reported_model
                    .as_deref()
                    .is_some_and(|model| !model.trim().is_empty() && model.len() <= 128)
        }
        _ => outcome.verdict.is_none() && outcome.reported_model.is_none(),
    };
    valid
        && (!outcome.recoverable
            || (outcome.attempt_id.is_some()
                && matches!(
                    outcome.state,
                    ReviewState::NotSent | ReviewState::FailedUnbilled
                )))
}

pub(super) async fn review(
    state: &AppState,
    batch_key: &str,
    items: &[Item],
    recover: Option<&Recover>,
    test_run: Option<&str>,
) -> Result<Vec<Outcome>, AppError> {
    let agent = state.vocabulary_agent.as_ref().ok_or_else(unavailable)?;
    let request = agent
        .client
        .post(format!(
            "{}/v2/lexicon/entry-assistant/direct/review-examples-v2",
            agent.base_url
        ))
        .bearer_auth(&agent.outbound_token)
        .timeout(REVIEW_TIMEOUT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(PROFILE_HEADER, PROFILE)
        .header(BATCH_HEADER, batch_key)
        .body(
            json!({"items":items, "recover":recover.into_iter().collect::<Vec<_>>()}).to_string(),
        );
    let request = if let Some(run) = test_run {
        request.header("X-TSZ-Test-Run", run)
    } else {
        request
    };
    let mut response = request.send().await.map_err(|_| unavailable())?;
    if response.status() == reqwest::StatusCode::CONFLICT {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "复核请求或恢复尝试已失效，请重新查看当前状态",
        ));
    }
    if !response.status().is_success() || !has_profile(response.headers()) {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 8192 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    validate_response(&bytes, batch_key, items)
}

fn validate_response(
    bytes: &[u8],
    batch_key: &str,
    items: &[Item],
) -> Result<Vec<Outcome>, AppError> {
    let result: Response = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
    if result.profile != PROFILE
        || result.batch_key != batch_key
        || result.items.len() != items.len()
    {
        return Err(unavailable());
    }
    let mut keyed = BTreeMap::new();
    for outcome in result.items {
        if !valid_outcome(&outcome) || keyed.insert(outcome.review_key.clone(), outcome).is_some() {
            return Err(unavailable());
        }
    }
    items
        .iter()
        .map(|item| keyed.remove(&item.review_key).ok_or_else(unavailable))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_batch_and_duplicate_or_foreign_item_keys() {
        let items = [
            Item {
                review_key: "a".into(),
                content: Value::Null,
            },
            Item {
                review_key: "b".into(),
                content: Value::Null,
            },
        ];
        let packet = |batch, first, second| {
            json!({"profile":PROFILE,"batch_key":batch,"items":[
                {"review_key":first,"state":"unknown"}, {"review_key":second,"state":"unknown"}
            ]})
            .to_string()
        };
        assert!(
            validate_response(
                packet("requested", "b", "a").as_bytes(),
                "requested",
                &items
            )
            .is_ok()
        );
        for payload in [
            packet("wrong", "a", "b"),
            packet("requested", "a", "a"),
            packet("requested", "a", "c"),
        ] {
            assert!(validate_response(payload.as_bytes(), "requested", &items).is_err());
        }
    }
}
