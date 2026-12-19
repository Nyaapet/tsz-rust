use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, Deserialize, ToSchema, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DictationAccent {
    Uk,
    Us,
}
impl DictationAccent {
    pub(super) fn locale(self) -> &'static str {
        match self {
            Self::Uk => "en-GB",
            Self::Us => "en-US",
        }
    }
    pub(super) fn speech(self) -> &'static str {
        match self {
            Self::Uk => "gb",
            Self::Us => "us",
        }
    }
}
#[derive(Serialize, Deserialize, ToSchema, sqlx::Type, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum DictationBatchState {
    Draft,
    Checking,
    Ready,
    Generating,
    Review,
    Publishing,
    Importing,
    Completed,
    Paused,
    Revoked,
    Expired,
    Blocked,
}

#[derive(Serialize, Deserialize, ToSchema, Clone)]
#[serde(deny_unknown_fields)]
pub struct DictationCandidate {
    pub source_id: String,
    pub entry_id: Uuid,
    pub publication_id: Uuid,
    pub sense_id: Uuid,
    pub sentence_id: Uuid,
    pub accent: DictationAccent,
    pub min_level: String,
    pub sentence: String,
    pub answer: String,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDictationBatch {
    pub request_id: Uuid,
    #[schema(min_items = 1, max_items = 5000)]
    pub items: Vec<DictationCandidate>,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveDictationBatch {
    pub manifest_hash: String,
    #[schema(minimum = 1, maximum = 100000000)]
    pub max_characters: i64,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DictationReviewItem {
    pub item_id: Uuid,
    pub sha256: String,
    pub accepted: bool,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewDictationBatch {
    #[schema(min_items = 1, max_items = 5000)]
    pub items: Vec<DictationReviewItem>,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct DictationBatchItem {
    pub id: Uuid,
    #[sqlx(json)]
    pub candidate: DictationCandidate,
    #[schema(required = true)]
    pub voice: Option<String>,
    pub characters: i32,
    #[schema(required = true)]
    pub asset_id: Option<Uuid>,
    #[schema(required = true)]
    pub sha256: Option<String>,
    #[schema(required = true)]
    pub accepted: Option<bool>,
    #[schema(required = true)]
    pub publication_id: Option<Uuid>,
    #[schema(required = true)]
    pub error: Option<String>,
}
#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct DictationBatch {
    pub id: Uuid,
    pub state: DictationBatchState,
    pub created_at: DateTime<Utc>,
    #[schema(required = true)]
    pub expires_at: Option<DateTime<Utc>>,
    #[schema(required = true)]
    pub manifest_hash: Option<String>,
    pub total: i64,
    pub entry_count: i64,
    pub sentence_count: i64,
    pub quoted_characters: i64,
    pub max_characters: i64,
    pub spent_characters: i64,
    pub generated: i64,
    pub accepted: i64,
    pub published: i64,
    pub imported: i64,
    #[schema(required = true)]
    pub error: Option<String>,
    #[sqlx(skip)]
    pub items: Vec<DictationBatchItem>,
}

#[derive(Clone, Debug)]
pub struct DictationBulkScope {
    pub(super) batch_ids: Vec<Uuid>,
    pub(super) max_characters: i64,
}

impl DictationBulkScope {
    pub fn new(mut batch_ids: Vec<Uuid>, max_characters: i64) -> Option<Self> {
        batch_ids.sort_unstable();
        ((2..=16).contains(&batch_ids.len())
            && batch_ids.iter().all(|id| !id.is_nil())
            && batch_ids.windows(2).all(|pair| pair[0] != pair[1])
            && (1..=100_000_000).contains(&max_characters))
        .then_some(Self {
            batch_ids,
            max_characters,
        })
    }

    pub(crate) fn from_config(value: &str) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Scope {
            batch_ids: Vec<Uuid>,
            max_characters: i64,
        }
        let scope: Scope = serde_json::from_str(value).ok()?;
        Self::new(scope.batch_ids, scope.max_characters)
    }
}

#[derive(Serialize, ToSchema)]
pub struct DictationBulkBatch {
    pub id: Uuid,
    pub total: i64,
    pub quoted_characters: i64,
    pub max_characters: i64,
}

#[derive(Serialize, ToSchema)]
pub struct DictationBulkPlan {
    pub manifest_hash: String,
    pub approved: bool,
    pub total: i64,
    pub quoted_characters: i64,
    pub max_characters: i64,
    pub batches: Vec<DictationBulkBatch>,
}
