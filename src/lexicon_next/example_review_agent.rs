//! One constrained batch over the B0 service-to-service model path.

use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) const BATCH_SIZE: usize = 12;
pub(super) const MODEL: &str = "opencode/opencode/deepseek-v4.1-flash-free";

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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    index: usize,
    verdict: Verdict,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    checks: Vec<Decision>,
    model: String,
}

pub(super) async fn review(
    state: &AppState,
    mut items: Vec<Value>,
) -> Result<Vec<Verdict>, AppError> {
    let unavailable = || {
        AppError::unavailable(
            ErrorCode::ServiceUnavailable,
            "例句语义检查未完成，请重试发布检查",
        )
    };
    let agent = state.vocabulary_agent.as_ref().ok_or_else(unavailable)?;
    for (index, item) in items.iter_mut().enumerate() {
        item["index"] = json!(index);
    }
    let response = agent
        .client
        .post(format!(
            "{}/v2/lexicon/entry-assistant/review-examples",
            agent.base_url
        ))
        .bearer_auth(&agent.outbound_token)
        .timeout(Duration::from_secs(43))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(json!({"items": items}).to_string())
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 8192 {
            return Err(unavailable());
        }
        bytes.extend(&chunk);
    }
    let result: Response = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if result.model != MODEL || result.checks.len() != items.len() {
        return Err(unavailable());
    }
    let mut ordered = vec![None; items.len()];
    for row in result.checks {
        if ordered
            .get_mut(row.index)
            .ok_or_else(unavailable)?
            .replace(row.verdict)
            .is_some()
        {
            return Err(unavailable());
        }
    }
    ordered
        .into_iter()
        .map(|item| item.ok_or_else(unavailable))
        .collect()
}
