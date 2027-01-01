use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecognitionPeer {
    pub id: Uuid,
    pub entry_id: Uuid,
    pub word: String,
    pub british_word: String,
    pub definition: String,
    pub level: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, ToSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecognitionDraft {
    pub category: String,
    pub short_definition: String,
    pub us_sentence: String,
    pub gb_sentence: String,
    pub common_text: bool,
    #[serde(default)]
    pub standalone_gloss: bool,
    pub distractors: Vec<RecognitionPeer>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreePracticeOpen {
    pub level: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreePracticeAnswer {
    pub question_id: Uuid,
    pub option_id: Uuid,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreePracticeAdvance {
    pub question_id: Uuid,
}

#[derive(Serialize, Deserialize, ToSchema, Clone)]
pub struct FreePracticeOption {
    pub id: Uuid,
    pub text: String,
}

#[derive(Serialize, ToSchema)]
pub struct FreePracticeQuestion {
    pub id: Uuid,
    pub ipa: Option<String>,
    pub word: String,
    pub entry_id: Uuid,
    pub pos: String,
    pub sentence: String,
    pub options: Vec<FreePracticeOption>,
}

#[derive(Serialize, ToSchema)]
pub struct FreePracticeFeedback {
    pub chosen_id: Uuid,
    pub correct_id: Uuid,
    pub correct: bool,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct FreePracticeList {
    pub level: String,
    pub total: i64,
    pub practiced: i64,
}

#[derive(Serialize, ToSchema)]
pub struct FreePractice {
    pub level: String,
    pub account_level: String,
    pub profile: String,
    pub total: i64,
    pub practiced: i64,
    pub lists: Vec<FreePracticeList>,
    pub question: Option<FreePracticeQuestion>,
    pub feedback: Option<FreePracticeFeedback>,
}
