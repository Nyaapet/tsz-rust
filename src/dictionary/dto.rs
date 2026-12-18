use crate::{
    api::PaginationMeta,
    lexicon::dto::RichTextV3,
    wordlists::dto::{WordlistEntry, WordlistText},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Clone, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DictionaryAudio {
    pub target_id: Uuid,
    pub asset_id: Uuid,
    pub locale: String,
    /// Present on locale-capable responses; optional in the contract for older servers.
    #[schema(required = false)]
    pub accent_group: crate::speech::locale::AccentGroup,
    /// Source text dialect, independent of the voice's native locale.
    #[schema(required = false)]
    pub source_dialect: crate::lexicon::dto::Dialect,
    #[serde(skip)]
    #[schema(ignore)]
    pub(crate) hd_flash: bool,
    #[serde(skip)]
    #[schema(ignore)]
    pub(crate) setting: Option<crate::lexicon::dto::VoiceSettingV3>,
    #[serde(skip)]
    #[schema(ignore)]
    pub(crate) default_recording: bool,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DictionaryExample {
    pub id: Uuid,
    pub sense_id: Uuid,
    pub texts: Vec<WordlistText>,
    pub translation: RichTextV3,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DictionaryEntry {
    pub content: WordlistEntry,
    pub audio: Vec<DictionaryAudio>,
    pub examples: Vec<DictionaryExample>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DictionaryPage {
    pub items: Vec<DictionaryEntry>,
    pub pagination: PaginationMeta,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub struct DictionaryQuery {
    #[param(min_length = 1, max_length = 100)]
    pub q: String,
    #[param(minimum = 1, default = 1)]
    pub page: Option<u32>,
    #[param(minimum = 1, maximum = 100, default = 50)]
    pub page_size: Option<u32>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupRequest {
    pub q: String,
    pub group: Option<LookupGroup>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupGroup {
    All,
    Prefix,
    Contains,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupOutcome {
    Exact,
    Ambiguous,
    Suggested,
    RelatedOnly,
    Empty,
    Unsupported,
}

#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupMatchKind {
    Headword,
    Regional,
    Inflection,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupSuggestionKind {
    Correction,
    Prefix,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupMatch {
    pub kind: LookupMatchKind,
    pub surface: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pos_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialect: Option<crate::lexicon::dto::Dialect>,
    pub sense_ids: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupSense {
    pub sense_id: Uuid,
    pub pos_id: Uuid,
    pub pos: String,
    pub gloss: String,
    pub level: String,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupCandidate {
    pub entry_id: Uuid,
    pub publication_id: Uuid,
    pub headword: String,
    pub kind: crate::lexicon::dto::WordEntryKindV3,
    pub matches: Vec<LookupMatch>,
    pub senses: Vec<LookupSense>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupSuggestion {
    pub kind: LookupSuggestionKind,
    pub candidate: LookupCandidate,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupPagination {
    pub page: u32,
    pub page_size: u32,
    pub has_more: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupResponse {
    pub outcome: LookupOutcome,
    pub has_related: bool,
    pub exact_groups: Vec<LookupCandidate>,
    pub suggestions: Vec<LookupSuggestion>,
    pub related: Vec<LookupCandidate>,
    pub pagination: LookupPagination,
    pub index_version: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupFeedbackCategory {
    MissingWord,
    MissingSense,
    Definition,
    Example,
    Audio,
}

impl LookupFeedbackCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingWord => "missing_word",
            Self::MissingSense => "missing_sense",
            Self::Definition => "definition",
            Self::Example => "example",
            Self::Audio => "audio",
        }
    }
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupFeedbackRequest {
    pub category: LookupFeedbackCategory,
    pub idempotency_key: Uuid,
    pub term: Option<String>,
    pub entry_id: Option<Uuid>,
    pub publication_id: Option<Uuid>,
    pub target_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupFeedbackReceipt {
    pub receipt_id: Uuid,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub struct SuggestQuery {
    #[param(min_length = 2, max_length = 100)]
    pub q: String,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DictionarySuggestion {
    pub entry_id: Uuid,
    pub term: String,
    pub pos: String,
    pub gloss: String,
    pub correction: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DictionarySuggestions {
    #[schema(max_items = 6)]
    pub items: Vec<DictionarySuggestion>,
}
