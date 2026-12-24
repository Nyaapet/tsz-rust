//! Candidate contract for the entry assistant, intentionally separate from the live router.

use super::{model::NextCapabilities, publication_model::NextPublicationPreview};
use crate::{
    api::meaning::PublicContract,
    error::ProblemDetails,
    openapi::{ProblemDetailsAddon, SecurityAddon},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    Modify, OpenApi, PartialSchema, ToSchema,
    openapi::{
        RefOr,
        schema::{ArrayBuilder, Object, OneOfBuilder, Ref, Schema},
    },
};
use uuid::Uuid;

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
pub enum EntryAssistantLocale {
    #[serde(rename = "en-GB")]
    BritishEnglish,
    #[serde(rename = "en-US")]
    AmericanEnglish,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantStart {
    pub request_id: Uuid,
    #[schema(minimum = 1)]
    pub base_revision: i64,
    pub target_locale: EntryAssistantLocale,
    #[schema(min_length = 1)]
    pub medium_locale: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantRetry {
    pub request_id: Uuid,
    #[schema(minimum = 1)]
    pub base_revision: i64,
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryAssistantStatus {
    Queued,
    Running,
    NeedsReview,
    NeedsAttention,
    Ready,
    Failed,
    Conflict,
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryAssistantStage {
    Generate,
    SemanticReview,
    Audio,
    Save,
    PublicationCheck,
}

/// Also used by the negotiated publication preview. Without negotiation, the
/// existing preview still emits only `node_id`, `field`, and `message` per issue.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantIssue {
    pub node_id: Uuid,
    pub field: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub variant_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub target_locale: Option<EntryAssistantLocale>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub translation_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub review_item_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, min_length = 1)]
    pub content_version: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantTask {
    pub task_id: Uuid,
    pub entry_id: Uuid,
    /// Saved draft revision that this status refers to.
    #[schema(minimum = 1)]
    pub base_revision: i64,
    pub target_locale: EntryAssistantLocale,
    pub medium_locale: String,
    pub status: EntryAssistantStatus,
    pub stage: EntryAssistantStage,
    pub audio_ready: u32,
    pub audio_total: u32,
    pub issues: Vec<EntryAssistantIssue>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantLatest {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required)]
    pub task: Option<EntryAssistantTask>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantConfirm {
    pub request_id: Uuid,
    #[schema(minimum = 1)]
    pub base_revision: i64,
    #[schema(min_length = 1)]
    pub content_version: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantConfirmed {
    pub review_item_id: Uuid,
    pub content_version: String,
    pub confirmed: bool,
}

/// Optional additions to NextCapabilities, emitted only for a client that sends
/// `x-tsz-next-sentence-review-items: v1`, and only after the feature is available.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryAssistantCapabilityFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub entry_assistant_tasks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_review_items: Option<bool>,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Entry assistant candidate contract", description = "Entry assistant task and review contract; publication readiness is added in B5."),
    paths(super::assistant_tasks::start, super::assistant_tasks::latest, super::assistant_tasks::retry, super::review_items::confirm),
    components(schemas(NextCapabilities, NextPublicationPreview, EntryAssistantCapabilityFields, ProblemDetails)),
    modifiers(&SecurityAddon, &ProblemDetailsAddon, &AssistantResponseSchemas, &PublicContract)
)]
pub struct EntryAssistantContract;

struct AssistantResponseSchemas;

fn schema_object(schema: RefOr<Schema>) -> Object {
    match schema {
        RefOr::T(Schema::Object(object)) => object,
        _ => unreachable!("entry assistant compose inputs are derived object schemas"),
    }
}

impl Modify for AssistantResponseSchemas {
    fn modify(&self, api: &mut utoipa::openapi::OpenApi) {
        let schemas = &mut api
            .components
            .as_mut()
            .expect("components are derived")
            .schemas;

        // Compose flat properties so neither strict schema rejects the other's fields.
        let mut capabilities = schema_object(NextCapabilities::schema());
        capabilities
            .properties
            .extend(schema_object(EntryAssistantCapabilityFields::schema()).properties);
        schemas.insert("EntryAssistantCapabilities".into(), capabilities.into());

        let issues = || ArrayBuilder::new().items(Ref::from_schema_name("EntryAssistantIssue"));
        let mut preview = schema_object(NextPublicationPreview::schema());
        for field in ["issues", "warnings"] {
            preview.properties.insert(field.into(), issues().into());
        }
        schemas.insert("EntryAssistantPublicationPreview".into(), preview.into());

        let mut review_issue = schema_object(EntryAssistantIssue::schema());
        review_issue.required.extend(
            [
                "sense_id",
                "sentence_id",
                "variant_id",
                "target_locale",
                "review_item_id",
                "content_version",
            ]
            .map(String::from),
        );
        let mut review_field = schema_object(String::schema());
        review_field.enum_values = Some(vec![
            json!("sentence_usage_review"),
            json!("sentence_translation_review"),
        ]);
        review_issue
            .properties
            .insert("field".into(), review_field.into());

        let status = schema_object(EntryAssistantStatus::schema());
        let task = schema_object(EntryAssistantTask::schema());
        let branch = |statuses: Vec<Value>| {
            let mut branch = task.clone();
            let mut status = status.clone();
            status.enum_values = Some(statuses);
            branch.properties.insert("status".into(), status.into());
            branch
        };
        let mut ready = branch(vec![json!("ready")]);
        ready
            .properties
            .insert("issues".into(), issues().max_items(Some(0)).into());
        let mut review = branch(vec![json!("needs_review")]);
        review.properties.insert(
            "issues".into(),
            ArrayBuilder::new()
                .items(review_issue)
                .min_items(Some(1))
                .into(),
        );
        let remaining = status
            .enum_values
            .as_ref()
            .expect("status is an enum")
            .iter()
            .filter(|value| **value != "ready" && **value != "needs_review")
            .cloned()
            .collect();
        let task = branch(remaining);
        schemas.insert(
            "EntryAssistantTask".into(),
            OneOfBuilder::new()
                .item(ready)
                .item(review)
                .item(task)
                .into(),
        );
    }
}
