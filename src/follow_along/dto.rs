use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongEntry {
    pub available: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongAvailability {
    pub available: bool,
    pub eligible_count: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub readiness: Option<FollowAlongReadiness>,
}

#[derive(Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum FollowAlongReadiness {
    Start { locale: FollowAlongLocale },
    Resume { locale: FollowAlongLocale },
    Empty { locale: FollowAlongLocale },
    Unavailable,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
pub enum FollowAlongLocale {
    #[serde(rename = "en-GB")]
    EnGb,
    #[serde(rename = "en-US")]
    EnUs,
}

impl FollowAlongLocale {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EnGb => "en-GB",
            Self::EnUs => "en-US",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongMeaning {
    pub text: String,
    #[schema(required = true)]
    pub cefr: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongQuestion {
    pub id: Uuid,
    #[schema(minimum = 1, maximum = 10)]
    pub position: i32,
    pub word: String,
    #[schema(required = true)]
    pub part_of_speech: Option<String>,
    #[schema(required = true)]
    pub ipa: Option<String>,
    pub locale: FollowAlongLocale,
    pub meanings: Vec<FollowAlongMeaning>,
    pub content_available: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FollowAlongRunState {
    Active,
    Completed,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongRun {
    pub id: Uuid,
    pub wordlist_id: Uuid,
    pub state: FollowAlongRunState,
    pub total_count: i32,
    pub handled_count: i32,
    pub confirmed_count: i32,
    pub uncertain_count: i32,
    pub skipped_count: i32,
    pub unpracticed_count: i32,
    #[schema(required = true)]
    pub current_question: Option<FollowAlongQuestion>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongAudio {
    pub url: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Serialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum FollowAlongOutcome {
    Confirmed,
    Uncertain,
    NoSpeech,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongAssessment {
    pub attempt_id: Uuid,
    pub outcome: FollowAlongOutcome,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongOperation {
    pub operation_id: Uuid,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowAlongAdvance {
    pub operation_id: Uuid,
    pub question_id: Uuid,
    #[schema(required = true)]
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub attempt_id: Option<Uuid>,
}
