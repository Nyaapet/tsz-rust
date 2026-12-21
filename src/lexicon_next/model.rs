use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::detection::NextDetection;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextEntryKind {
    Word,
    Phrase,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextForm {
    pub id: Uuid,
    /// Actual content locale, never the editor's current selection.
    pub locale: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextDefinitionStyle {
    Definition,
    Sentence,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextDefinition {
    /// Independent assessment; omission means not assessed (never inherited from the sense).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_string"
    )]
    #[schema(nullable = false, pattern = "^(Pre-A1|A1|A2|B1|B2|C1|C2)$")]
    pub level: Option<String>,
    /// true is an explicit choice; omission means no choice has been made.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_bool"
    )]
    #[schema(schema_with = definition_unbound_schema)]
    pub grammar_unbound: Option<bool>,
    /// English annotated body. text must equal its plain text projection.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_definition_content"
    )]
    #[schema(nullable = false)]
    pub content: Option<crate::lexicon::dto::RichTextV3>,
    /// English word and phrase links. Omit to preserve links on an unchanged definition.
    /// Send an empty array to clear them. Ranges use Unicode scalar offsets in text.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "super::sentence_model::non_null_associations"
    )]
    #[schema(nullable = false, max_items = 100)]
    pub associations: Option<Vec<super::sentence_model::NextSentenceAnnotation>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_voice_profile"
    )]
    #[schema(nullable = false)]
    pub voice_profile: Option<crate::lexicon::dto::VoiceProfileV3>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(max_items = 8)]
    pub audio_assets: Vec<crate::lexicon::audio_assets::dto::AudioAsset>,
    pub id: Uuid,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_uuid"
    )]
    #[schema(nullable = false)]
    pub grammar_structure_id: Option<Uuid>,
    pub locale: String,
    pub text: String,
    pub style: NextDefinitionStyle,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEquivalent {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_equivalent_metadata"
    )]
    #[schema(nullable = false)]
    pub metadata: Option<NextEquivalentMetadata>,
    pub id: Uuid,
    pub locale: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEquivalentMetadata {
    pub register_ids: Vec<Uuid>,
    pub domain_ids: Vec<Uuid>,
    /// Only independently assessed scores; inherited values are never stored.
    pub commonness: Vec<NextEquivalentScore>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEquivalentScore {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_uuid"
    )]
    #[schema(nullable = false)]
    pub domain_id: Option<Uuid>,
    /// Manual estimate, not a percentage. Exactly one decimal place on output.
    #[schema(
        pattern = "^(?:0?0\\.[1-9]|(?:0?[1-9]|[1-9][0-9])(?:\\.[0-9])?|100(?:\\.0)?)$",
        example = "95.0"
    )]
    pub score: String,
    /// Set by the server; unchanged scores retain their original assessment time.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_assessed_at"
    )]
    #[schema(nullable = false)]
    pub assessed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextRelationTags {
    pub relation_id: Uuid,
    #[schema(max_items = 1000)]
    pub tag_ids: Vec<Uuid>,
}

fn non_null_relation_tags<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<NextRelationTags>>, D::Error> {
    Vec::<NextRelationTags>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextSense {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_id_list"
    )]
    #[schema(nullable = false, max_items = 1000)]
    pub tag_ids: Option<Vec<Uuid>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_relation_tags"
    )]
    #[schema(nullable = false)]
    pub relation_tags: Option<Vec<NextRelationTags>>,
    /// Dedicated groups of the same part of speech. Omission preserves surviving links; [] clears them.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_id_list"
    )]
    #[schema(nullable = false, max_items = 2000)]
    pub form_group_ids: Option<Vec<Uuid>>,
    /// Omission preserves saved links. An empty array clears them.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_component_usages"
    )]
    #[schema(nullable = false, max_items = 100)]
    pub component_usages: Option<Vec<NextPhraseComponentUsage>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_relations"
    )]
    #[schema(nullable = false)]
    pub relations: Option<Vec<crate::lexicon::dto::WordRelationWritableV3>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_id_list"
    )]
    #[schema(nullable = false)]
    pub sentence_ids: Option<Vec<Uuid>>,
    /// Locales explicitly declared to have no suitable equivalents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub no_equivalents: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_string"
    )]
    #[schema(nullable = false)]
    pub level: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_string"
    )]
    #[schema(nullable = false)]
    pub frequency: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_bool"
    )]
    #[schema(nullable = false)]
    pub depends_on_context: Option<bool>,
    pub id: Uuid,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_string"
    )]
    #[schema(nullable = false)]
    pub sub_pos: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_uuid"
    )]
    #[schema(nullable = false)]
    pub sense_group_id: Option<Uuid>,
    /// Language-specific code; null is an incomplete draft, not an inferred POS.
    #[schema(required)]
    pub part_of_speech: Option<String>,
    pub definitions: Vec<NextDefinition>,
    pub equivalents: Vec<NextEquivalent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextPhraseComponentUsage {
    /// New links must use `lexicon_next`. Existing `v3` links may be retained in a draft.
    pub target_source: crate::lexicon::dto::AssociationTargetSource,
    pub usage: crate::lexicon::dto::PhraseComponentUsageV3,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextSenseGroup {
    pub id: Uuid,
    #[schema(max_length = 200)]
    pub name_zh: String,
    #[schema(max_length = 200)]
    pub name_en: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_string"
    )]
    #[schema(nullable = false, max_length = 200)]
    pub subtitle_zh: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_string"
    )]
    #[schema(nullable = false, max_length = 200)]
    pub subtitle_en: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextGrammarVariant {
    pub id: Uuid,
    pub locale: String,
    pub content: crate::lexicon::dto::RichTextV3,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_form_links"
    )]
    #[schema(nullable = false, max_items = 100)]
    pub form_links: Option<Vec<crate::lexicon::dto::GrammarFormLinkV3>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_voice_profile"
    )]
    #[schema(nullable = false)]
    pub voice_profile: Option<crate::lexicon::dto::VoiceProfileV3>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(max_items = 8)]
    pub audio_assets: Vec<crate::lexicon::audio_assets::dto::AudioAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextGrammarStructure {
    pub id: Uuid,
    pub part_of_speech: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_string"
    )]
    #[schema(nullable = false)]
    pub sub_pos: Option<String>,
    /// Negotiated with x-tsz-next-grammar-multi-sub-pos: v1. Mutually exclusive with sub_pos.
    /// Unique nonempty codes under this part of speech. An empty array clears the selection.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_sub_pos_codes"
    )]
    #[schema(nullable = false)]
    pub sub_pos_codes: Option<Vec<String>>,
    pub variants: Vec<NextGrammarVariant>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextGrammarIssue {
    pub node_id: Uuid,
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextFormQuestionEligibility {
    pub form_id: Uuid,
    pub eligible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextDraft {
    /// Per concrete form binding, independent of shared spelling and pronunciation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub form_question_eligibility: Vec<NextFormQuestionEligibility>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_grammars"
    )]
    #[schema(nullable = false)]
    pub grammar_structures: Option<Vec<NextGrammarStructure>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_sense_groups"
    )]
    #[schema(nullable = false)]
    pub sense_groups: Option<Vec<NextSenseGroup>>,
    #[schema(minimum = 1, maximum = 1)]
    pub schema_version: i32,
    pub headword: String,
    pub forms: Vec<NextForm>,
    pub senses: Vec<NextSense>,
    /// V1 editor content, with independent lexicon-next identities.
    #[serde(
        default,
        deserialize_with = "non_null_form_editor",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    pub form_editor: Option<crate::lexicon::dto::SharedFormsStepContentV3>,
}

pub(crate) fn strip_legacy_creation_detection(value: &mut serde_json::Value) {
    if let Some(object) = value.as_object_mut() {
        object.remove("creation_detection");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialect_senses: Option<Vec<super::dialect_pairs::NextDialectSense>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_resources: Option<Vec<super::sentence_model::NextSentence>>,
    /// Immutable snapshot of the create-step detection result.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub creation_detection: Option<super::detection::NextDetection>,
    pub id: Uuid,
    /// Immutable draft ownership, negotiated by x-tsz-next-medium-ownership: v1.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub medium_locale: Option<String>,
    pub target_language: String,
    pub kind: NextEntryKind,
    pub owner_id: Uuid,
    pub revision: i64,
    pub updated_at: DateTime<Utc>,
    pub draft: NextDraft,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateNextEntry {
    /// Optional creation intent, also accepted as Idempotency-Key. Both must match when present.
    /// Including the body field makes older strict servers reject a keyed request before writing.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_uuid"
    )]
    #[schema(nullable = false)]
    pub idempotency_key: Option<Uuid>,
    pub target_language: String,
    /// Old clients default to Simplified Chinese; ownership does not change on save.
    #[serde(default = "default_medium_locale")]
    pub medium_locale: String,
    pub kind: NextEntryKind,
    pub headword: String,
    /// Optional create-step snapshot, accepted only with the v1 capability header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub creation_detection: Option<NextDetection>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveNextDraft {
    #[serde(default)]
    #[schema(max_items = 1000)]
    pub dialect_changes: Vec<super::dialect_pairs::NextDialectChange>,
    #[serde(default)]
    #[schema(max_items = 1000)]
    pub sentence_changes: Vec<super::sentence_model::NextSentenceDraftChange>,
    #[schema(minimum = 1)]
    pub expected_revision: i64,
    /// Complete draft, including every locale. Omitted nodes are removed from the current draft.
    pub draft: NextDraft,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextLanguageCapability {
    pub target_language: String,
    pub target_locales: Vec<String>,
    pub medium_locales: Vec<String>,
    pub common_target_locale: String,
    pub part_of_speech_codes: Vec<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub dedicated_forms: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub entry_assistant_tasks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_review_items: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub create_idempotency: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_component_usages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_question_eligibility: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reading_spelling_speech: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub creation_snapshot: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialect_pairs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_drafts: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub relations: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_details: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentences: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub definition_details: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub definition_associations: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub equivalent_metadata: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_metadata: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grammar_audio: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grammar_structures: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grammar_form_links: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grammar_multi_sub_pos: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_associations: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub medium_ownership: Option<bool>,
    #[schema(minimum = 1, maximum = 1)]
    pub schema_version: i32,
    pub language_rules_version: String,
    pub languages: Vec<NextLanguageCapability>,
    pub manual_drafts: bool,
    pub generation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub generation_candidates: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub equivalent_suggestions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub section_generation_candidates: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub dictionary_refresh: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub example_review: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pre_a1_editing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pre_a1_publishing: Option<bool>,
    pub publishing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub form_editor: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_groups: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_group_subtitles: Option<bool>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextDraftSchemaCompatibility {
    #[schema(minimum = 1)]
    pub draft_schema_version: i32,
    #[schema(min_items = 1)]
    pub supported_draft_schema_versions: Vec<i32>,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct NextViewQuery {
    pub target_locale: String,
    pub medium_locale: String,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct NextListQuery {
    pub target_language: Option<String>,
    pub medium_locale: Option<String>,
    pub headword: Option<String>,
    pub kind: Option<NextEntryKind>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct NextEntrySummary {
    pub id: Uuid,
    pub target_language: String,
    #[schema(value_type = NextEntryKind)]
    pub kind: String,
    pub headword: String,
    pub owner_id: Uuid,
    pub revision: i64,
    pub updated_at: DateTime<Utc>,
    pub part_of_speech: Vec<String>,
    #[schema(required)]
    pub gloss: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEntryList {
    pub items: Vec<NextEntrySummary>,
    pub pagination: crate::api::PaginationMeta,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextSenseView {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_id_list"
    )]
    #[schema(nullable = false, max_items = 1000)]
    pub tag_ids: Option<Vec<Uuid>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_relation_tags"
    )]
    #[schema(nullable = false)]
    pub relation_tags: Option<Vec<NextRelationTags>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, max_items = 100)]
    pub component_usages: Option<Vec<NextPhraseComponentUsage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub relations: Option<Vec<crate::lexicon::dto::WordRelationWritableV3>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_ids: Option<Vec<Uuid>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub no_equivalents: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub frequency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub depends_on_context: Option<bool>,
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_group_id: Option<Uuid>,
    pub target_definitions: Vec<NextDefinition>,
    pub medium_definitions: Vec<NextDefinition>,
    pub equivalents: Vec<NextEquivalent>,
    pub missing_target_definitions: bool,
    pub missing_medium_definitions: bool,
    pub missing_equivalents: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEntryView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialect_senses: Option<Vec<super::dialect_pairs::NextDialectSense>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sentence_resources: Option<Vec<super::sentence_model::NextSentence>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grammar_structures: Option<Vec<NextGrammarStructure>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grammar_issues: Option<Vec<NextGrammarIssue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sense_groups: Option<Vec<NextSenseGroup>>,
    pub entry_id: Uuid,
    pub revision: i64,
    pub target_locale: String,
    pub medium_locale: String,
    pub forms: Vec<NextForm>,
    pub missing_forms: bool,
    pub senses: Vec<NextSenseView>,
}

fn non_null_component_usages<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<NextPhraseComponentUsage>>, D::Error> {
    Vec::<NextPhraseComponentUsage>::deserialize(deserializer).map(Some)
}

fn non_null_form_editor<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::lexicon::dto::SharedFormsStepContentV3>, D::Error> {
    crate::lexicon::dto::SharedFormsStepContentV3::deserialize(deserializer).map(Some)
}

fn non_null_uuid<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Uuid>, D::Error> {
    Uuid::deserialize(deserializer).map(Some)
}
fn non_null_sense_groups<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<NextSenseGroup>>, D::Error> {
    Vec::<NextSenseGroup>::deserialize(deserializer).map(Some)
}

fn default_medium_locale() -> String {
    "zh-Hans".into()
}

fn non_null_grammars<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<NextGrammarStructure>>, D::Error> {
    Vec::<NextGrammarStructure>::deserialize(deserializer).map(Some)
}

fn non_null_form_links<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<crate::lexicon::dto::GrammarFormLinkV3>>, D::Error> {
    Vec::<crate::lexicon::dto::GrammarFormLinkV3>::deserialize(deserializer).map(Some)
}

fn non_null_sub_pos_codes<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(deserializer).map(Some)
}

fn non_null_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

pub(super) fn non_null_voice_profile<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::lexicon::dto::VoiceProfileV3>, D::Error> {
    crate::lexicon::dto::VoiceProfileV3::deserialize(deserializer).map(Some)
}

fn non_null_id_list<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<Uuid>>, D::Error> {
    Vec::<Uuid>::deserialize(deserializer).map(Some)
}

fn non_null_bool<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

fn non_null_equivalent_metadata<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NextEquivalentMetadata>, D::Error> {
    NextEquivalentMetadata::deserialize(deserializer).map(Some)
}
fn non_null_assessed_at<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DateTime<Utc>>, D::Error> {
    DateTime::<Utc>::deserialize(deserializer).map(Some)
}

fn non_null_definition_content<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::lexicon::dto::RichTextV3>, D::Error> {
    crate::lexicon::dto::RichTextV3::deserialize(deserializer).map(Some)
}

fn definition_unbound_schema() -> utoipa::openapi::schema::Object {
    utoipa::openapi::schema::ObjectBuilder::new()
        .schema_type(utoipa::openapi::schema::Type::Boolean)
        .enum_values(Some([true]))
        .build()
}

fn non_null_relations<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<crate::lexicon::dto::WordRelationWritableV3>>, D::Error> {
    Vec::deserialize(deserializer).map(Some)
}
