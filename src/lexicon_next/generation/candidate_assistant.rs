//! Shared read-only boundary for candidate questions. Never retry an ambiguous model call.
use super::*;
use crate::lexicon::assistant::AssistantHistoryRole;

// Keep the original OpenAPI names for consumers of the form assistant.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFormAssistantMessage {
    role: AssistantHistoryRole,
    #[schema(min_length = 1, max_length = 2000)]
    content: String,
}

#[derive(PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextFormAssistantResultType {
    Answer,
    Proposal,
    Clarification,
    InsufficientEvidence,
}

fn valid_message(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= 2000
}

pub(super) fn valid_question(
    request_id: Uuid,
    source_run_id: Uuid,
    generation: &NextAgentInput,
    question: &str,
    history: &[NextFormAssistantMessage],
) -> bool {
    !request_id.is_nil()
        && !source_run_id.is_nil()
        && !generation.force_refresh
        && valid_message(question)
        && history.len() <= 6
        && history.iter().all(|item| valid_message(&item.content))
}

pub(super) fn validate_reply(
    expected: (Uuid, u32),
    received: (Uuid, u32),
    result_type: &NextFormAssistantResultType,
    answer: &str,
    changes_empty: bool,
    sources: &[NextAgentSource],
) -> Result<(), AppError> {
    if received != expected
        || !valid_message(answer)
        || (*result_type == NextFormAssistantResultType::Proposal) == changes_empty
        || sources.iter().any(|source| {
            source.status != "found"
                || source.source.trim().is_empty()
                || source.excerpt.trim().is_empty()
        })
    {
        return Err(unavailable());
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum CandidateAssistant {
    Form,
    Example,
}

impl CandidateAssistant {
    pub(super) fn invalid(self) -> AppError {
        AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            match self {
                Self::Form => "请核对词形、提问和对话记录",
                Self::Example => "请核对例句、提问和对话记录",
            },
        )
    }

    async fn read_reply<T: DeserializeOwned>(self, response: Response) -> Result<T, AppError> {
        match response.status() {
            StatusCode::CONFLICT | StatusCode::SERVICE_UNAVAILABLE => {
                let status = response.status();
                let problem: Value = decode_body(response, 4096).await?;
                Err(match (status, problem["code"].as_str()) {
                    (StatusCode::CONFLICT, Some("candidate_stale")) => AppError::conflict(
                        ErrorCode::RevisionConflict,
                        None,
                        match self {
                            Self::Form => "词形候选已变化或过期，请重新获取候选",
                            Self::Example => "例句候选已变化或过期，请重新获取候选",
                        },
                    ),
                    (StatusCode::CONFLICT, Some("run_scope_changed")) => AppError::conflict(
                        ErrorCode::IdempotencyConflict,
                        None,
                        "同一提问编号不能用于不同内容",
                    ),
                    (StatusCode::CONFLICT, Some("request_expired" | "request_in_progress")) => {
                        AppError::conflict(
                            ErrorCode::IdempotencyConflict,
                            None,
                            "提问已受理或答复已过期，请勿重复提交",
                        )
                    }
                    (StatusCode::SERVICE_UNAVAILABLE, Some("result_unknown")) => {
                        AppError::unavailable(
                            ErrorCode::ServiceUnavailable,
                            "本次提问结果未知，请勿重复提交",
                        )
                    }
                    _ => unavailable(),
                })
            }
            StatusCode::TOO_MANY_REQUESTS => Err(AppError::rate_limited(
                ErrorCode::LexiconAssistantRateLimited,
                "提问过于频繁，请稍后再试",
            )),
            StatusCode::UNPROCESSABLE_ENTITY => Err(self.invalid()),
            _ => decode(response).await,
        }
    }

    pub(super) async fn ask<T: DeserializeOwned>(
        self,
        state: &AppState,
        auth: &AdminAuth,
        id: Uuid,
        deadline: GenerationAgentDeadline,
        generation: &NextAgentInput,
        mut request: Value,
    ) -> Result<T, AppError> {
        let check_access = || {
            editable(
                state,
                auth,
                id,
                generation.base_revision,
                &generation.sections,
            )
        };
        let output = tokio::time::timeout_at(deadline.0, async {
            let entry = check_access().await?;
            let (config, body, _, _) = prepare(state, auth, id, generation, entry, None).await?;
            request["generation"] = serde_json::from_str(&body).map_err(|_| unavailable())?;
            // Keep one per-editor question budget, including existing form reservations.
            reserve_generation_action(
                state,
                auth.subject,
                "form-assistant",
                "提问过于频繁，请稍后再试",
            )
            .await?;
            let timeout = deadline
                .0
                .checked_duration_since(tokio::time::Instant::now())
                .filter(|time| !time.is_zero())
                .ok_or_else(unavailable)?;
            let response = send(
                config,
                match self {
                    Self::Form => "form-assistant",
                    Self::Example => "example-assistant",
                },
                &request.to_string(),
                timeout,
                true,
                false,
            )
            .await?;
            self.read_reply(response).await
        })
        .await
        .map_err(|_| unavailable())??;
        check_access().await?;
        Ok(output)
    }
}
