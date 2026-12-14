//! A question is scoped to a single candidate row. No draft mutation or model retry.
use super::candidate_assistant::*;
use super::*;
use crate::lexicon::assistant::candidates::AssistantCandidateForm;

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

impl NextFormAssistantInput {
    fn validate(&self) -> Result<(), AppError> {
        if !valid_question(
            self.request_id,
            self.source_run_id,
            &self.generation,
            &self.question,
            &self.history,
        ) || self.generation.sections != [NextAgentSection::Forms]
            || self.target.form_type != self.current.form_type
            || self.target.field.is_some() != self.target.dialect.is_some()
            || language::text(&self.target.pos, 80).is_err()
            || language::text(&self.target.form_type, 80).is_err()
        {
            return Err(CandidateAssistant::Form.invalid());
        }
        for variant in [&self.current.uk, &self.current.us] {
            if language::text(&variant.spelling, 100).is_err()
                || variant.spelling.trim() != variant.spelling
                || (!variant.dict_phonetic.is_empty()
                    && language::text(&variant.dict_phonetic, 200).is_err())
            {
                return Err(CandidateAssistant::Form.invalid());
            }
        }
        Ok(())
    }

    fn validate_result(&self, output: &NextFormAssistantResult) -> Result<(), AppError> {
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
    let output = CandidateAssistant::Form
        .ask(&state, &auth, id, deadline, &input.generation, json!(input))
        .await?;
    input.validate_result(&output)?;
    Ok(Json(output))
}
