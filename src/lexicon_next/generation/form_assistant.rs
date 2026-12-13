//! A question is scoped to a single candidate row. No draft mutation or model retry.
use super::*;
use crate::lexicon::assistant::{AssistantHistoryRole, candidates::AssistantCandidateForm};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextFormAssistantDialect {
    Uk,
    Us,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextFormAssistantField {
    Spelling,
    DictPhonetic,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    // Explicit null is a request data error, unlike an omitted row-level selector.
    Option::<T>::deserialize(deserializer)?
        .ok_or_else(|| serde::de::Error::custom("selector cannot be null"))
        .map(Some)
}

/// Omit both dialect and field to address the whole row.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFormAssistantTarget {
    #[schema(min_length = 1, max_length = 80)]
    pos: String,
    #[schema(min_length = 1, max_length = 80)]
    form_type: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(nullable = false)]
    dialect: Option<NextFormAssistantDialect>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(nullable = false)]
    field: Option<NextFormAssistantField>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFormAssistantMessage {
    role: AssistantHistoryRole,
    #[schema(min_length = 1, max_length = 2000)]
    content: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFormAssistantInput {
    /// Original candidate context, forms only, without force_refresh.
    generation: NextAgentInput,
    request_id: Uuid,
    source_run_id: Uuid,
    #[schema(minimum = 0)]
    candidate_revision: u32,
    target: NextFormAssistantTarget,
    current: AssistantCandidateForm,
    #[schema(min_length = 1, max_length = 2000)]
    question: String,
    #[schema(max_items = 6)]
    history: Vec<NextFormAssistantMessage>,
}

#[derive(PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextFormAssistantResultType {
    Answer,
    Proposal,
    Clarification,
    InsufficientEvidence,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFormAssistantChange {
    dialect: NextFormAssistantDialect,
    field: NextFormAssistantField,
    #[schema(max_length = 200)]
    before: String,
    #[schema(min_length = 1, max_length = 200)]
    after: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFormAssistantResult {
    request_id: Uuid,
    #[schema(minimum = 0)]
    candidate_revision: u32,
    result_type: NextFormAssistantResultType,
    #[schema(min_length = 1, max_length = 2000)]
    answer: String,
    #[schema(max_items = 4)]
    changes: Vec<NextFormAssistantChange>,
    sources: Vec<NextAgentSource>,
}

fn valid_message(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= 2000
}

fn invalid() -> AppError {
    AppError::unprocessable(ErrorCode::InvalidRequestBody, "请核对词形、提问和对话记录")
}

impl NextFormAssistantInput {
    fn validate(&self) -> Result<(), AppError> {
        if self.request_id.is_nil()
            || self.source_run_id.is_nil()
            || self.generation.force_refresh
            || self.generation.sections != [NextAgentSection::Forms]
            || self.target.form_type != self.current.form_type
            || self.target.field.is_some() != self.target.dialect.is_some()
            || language::text(&self.target.pos, 80).is_err()
            || language::text(&self.target.form_type, 80).is_err()
            || !valid_message(&self.question)
            || self.history.len() > 6
            || self
                .history
                .iter()
                .any(|item| !valid_message(&item.content))
        {
            return Err(invalid());
        }
        for variant in [&self.current.uk, &self.current.us] {
            if language::text(&variant.spelling, 100).is_err()
                || variant.spelling.trim() != variant.spelling
                || (!variant.dict_phonetic.is_empty()
                    && language::text(&variant.dict_phonetic, 200).is_err())
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn validate_result(&self, output: &NextFormAssistantResult) -> Result<(), AppError> {
        if self.request_id != output.request_id
            || self.candidate_revision != output.candidate_revision
            || !valid_message(&output.answer)
            || (output.result_type == NextFormAssistantResultType::Proposal)
                == output.changes.is_empty()
            || output.sources.iter().any(|source| {
                source.status != "found"
                    || source.source.trim().is_empty()
                    || source.excerpt.trim().is_empty()
            })
        {
            return Err(unavailable());
        }
        let mut seen = BTreeSet::new();
        for change in &output.changes {
            let variant = match change.dialect {
                NextFormAssistantDialect::Uk => &self.current.uk,
                NextFormAssistantDialect::Us => &self.current.us,
            };
            let (original, limit) = match change.field {
                NextFormAssistantField::Spelling => (&variant.spelling, 100),
                NextFormAssistantField::DictPhonetic => (&variant.dict_phonetic, 200),
            };
            if self
                .target
                .dialect
                .is_some_and(|dialect| dialect != change.dialect)
                || self.target.field.is_some_and(|field| field != change.field)
                || !seen.insert((change.dialect, change.field))
                || &change.before != original
                || change.before == change.after
                || change.after.trim() != change.after
                || language::text(&change.after, limit).is_err()
            {
                return Err(unavailable());
            }
        }
        Ok(())
    }
}

async fn read_reply(response: Response) -> Result<NextFormAssistantResult, AppError> {
    match response.status() {
        StatusCode::CONFLICT | StatusCode::SERVICE_UNAVAILABLE => {
            let status = response.status();
            let problem: Value = decode_body(response, 4096).await?;
            Err(match (status, problem["code"].as_str()) {
                (StatusCode::CONFLICT, Some("candidate_stale")) => AppError::conflict(
                    ErrorCode::RevisionConflict,
                    None,
                    "词形候选已变化或过期，请重新获取候选",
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
                (StatusCode::SERVICE_UNAVAILABLE, Some("result_unknown")) => AppError::unavailable(
                    ErrorCode::ServiceUnavailable,
                    "本次提问结果未知，请勿重复提交",
                ),
                _ => unavailable(),
            })
        }
        StatusCode::TOO_MANY_REQUESTS => Err(AppError::rate_limited(
            ErrorCode::LexiconAssistantRateLimited,
            "提问过于频繁，请稍后再试",
        )),
        StatusCode::UNPROCESSABLE_ENTITY => Err(invalid()),
        _ => decode(response).await,
    }
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries/{id}/generation/assistant",
    tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("id"=Uuid,Path)),
    request_body=NextFormAssistantInput,
    responses((status=200,body=NextFormAssistantResult),(status=401),(status=403),
        (status=404),(status=409),(status=422),(status=429),(status=503)))]
pub(crate) async fn ask_form_candidate(
    State(state): State<AppState>,
    Extension(deadline): Extension<GenerationAgentDeadline>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<NextFormAssistantInput>,
) -> Result<Json<NextFormAssistantResult>, AppError> {
    input.validate()?;
    let generation = &input.generation;
    let check_access = || {
        editable(
            &state,
            &auth,
            id,
            generation.base_revision,
            &generation.sections,
        )
    };
    let output = tokio::time::timeout_at(deadline.0, async {
        let entry = check_access().await?;
        let (config, body, _, _) = prepare(&state, &auth, id, generation, entry, None).await?;
        let mut request = json!(input);
        request["generation"] = serde_json::from_str(&body).map_err(|_| unavailable())?;
        reserve_generation_action(
            &state,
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
            "form-assistant",
            &request.to_string(),
            timeout,
            true,
            false,
        )
        .await?;
        read_reply(response).await
    })
    .await
    .map_err(|_| unavailable())??;
    input.validate_result(&output)?;
    check_access().await?;
    Ok(Json(output))
}
