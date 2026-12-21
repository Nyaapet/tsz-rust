//! Ask about one original example index and validate changes against its edited copy.
use super::candidate_assistant::*;
use super::*;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextExampleAssistantTarget {
    /// Zero-based index in the original proposals, before filtering or sorting.
    #[schema(minimum = 0)]
    index: usize,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextExampleAssistantCurrent {
    #[schema(min_length = 1, max_length = 500)]
    text: String,
    #[schema(value_type = CefrLevel)]
    level: String,
    /// Empty if there is no translation in the entry's medium locale.
    #[schema(max_length = 500)]
    translation: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextExampleAssistantInput {
    /// Original examples-only generation scope, including preferences if supplied.
    generation: NextAgentInput,
    request_id: Uuid,
    source_run_id: Uuid,
    #[schema(minimum = 0)]
    candidate_revision: u32,
    target: NextExampleAssistantTarget,
    current: NextExampleAssistantCurrent,
    #[schema(min_length = 1, max_length = 2000)]
    question: String,
    #[schema(max_items = 6)]
    history: Vec<NextFormAssistantMessage>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextExampleAssistantField {
    Text,
    Level,
    Translation,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextExampleAssistantChange {
    field: NextExampleAssistantField,
    #[schema(max_length = 500)]
    before: String,
    #[schema(min_length = 1, max_length = 500)]
    after: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextExampleAssistantResult {
    request_id: Uuid,
    #[schema(minimum = 0)]
    candidate_revision: u32,
    result_type: NextFormAssistantResultType,
    #[schema(min_length = 1, max_length = 2000)]
    answer: String,
    #[schema(max_items = 3)]
    changes: Vec<NextExampleAssistantChange>,
    sources: Vec<NextAgentSource>,
}

impl NextExampleAssistantInput {
    fn validate(&self) -> Result<(), AppError> {
        if !valid_question(
            self.request_id,
            self.source_run_id,
            &self.generation,
            &self.question,
            &self.history,
        ) || !self.generation.single_sense_examples()
            || !valid_level(&self.current.level)
            || language::text(&self.current.text, 500).is_err()
            || (!self.current.translation.is_empty()
                && language::text(&self.current.translation, 500).is_err())
        {
            return Err(CandidateAssistant::Example.invalid());
        }
        Ok(())
    }

    fn validate_result(&self, output: &NextExampleAssistantResult) -> Result<(), AppError> {
        validate_reply(
            (self.request_id, self.candidate_revision),
            (output.request_id, output.candidate_revision),
            &output.result_type,
            &output.answer,
            output.changes.is_empty(),
            &output.sources,
        )?;
        let mut seen = BTreeSet::new();
        for change in &output.changes {
            let original = match change.field {
                NextExampleAssistantField::Text => &self.current.text,
                NextExampleAssistantField::Level => &self.current.level,
                NextExampleAssistantField::Translation => &self.current.translation,
            };
            if !seen.insert(change.field)
                || &change.before != original
                || change.before == change.after
                || change.after.trim() != change.after
                || language::text(&change.after, 500).is_err()
                || (change.field == NextExampleAssistantField::Level
                    && (!valid_level(&change.after)
                        || (change.after == "Pre-A1"
                            && !self
                                .generation
                                .example_options
                                .as_ref()
                                .is_some_and(|o| o.levels.iter().any(|v| v == "Pre-A1")))))
            {
                return Err(unavailable());
            }
        }
        Ok(())
    }
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries/{id}/generation/example-assistant",
    tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("id"=Uuid,Path),
    ("x-tsz-next-section-candidates"=String,Header,description="v1 identifies the shared section candidate.")),
    request_body=NextExampleAssistantInput,
    responses((status=200,body=NextExampleAssistantResult),(status=401),(status=403),
        (status=404),(status=409),(status=422),(status=429),(status=503)))]
pub(crate) async fn ask_example_candidate(
    State(state): State<AppState>,
    Extension(deadline): Extension<GenerationAgentDeadline>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<NextExampleAssistantInput>,
) -> Result<Json<NextExampleAssistantResult>, AppError> {
    if !supports_section_candidates(&headers) {
        return Err(CandidateAssistant::Example.invalid());
    }
    input.validate()?;
    let output = CandidateAssistant::Example
        .ask(&state, &auth, id, deadline, &input.generation, json!(input))
        .await?;
    input.validate_result(&output)?;
    Ok(Json(output))
}
