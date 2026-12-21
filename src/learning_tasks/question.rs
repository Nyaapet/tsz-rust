//! Versioned, deterministic publication-to-question projection. Never a public answer DTO.
pub mod structured;

use super::dto::{LearningContext, LearningExclusions, LearningPrompt};
use crate::{
    error::{AppError, ErrorCode},
    lexicon::{
        dto::WordDefinitionV3,
        published::{PublishedContentV3, allowed_form_senses},
    },
    platform::text::{display_v1, key_v1},
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;
pub const GENERATION_VERSION: &str = "zh_base_v1";
pub const WORDLIST_GRADING_VERSION: &str = "wordlist_mixed_v1";
pub const WORDLIST_GENERATION_VERSION: &str = "wordlist_all_v1";
pub const GRADING_VERSION: &str = "spelling_exact_v1";
pub const ANSWER_NORMALIZATION_VERSION: i16 = 1;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dictation: Option<super::skills::dictation::DictationSnapshot>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) post_answer_form: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) custom_options: Vec<super::skills::custom::OptionSnapshot>,
    // None keeps legacy cycles on their original rotation policy.
    // Some([]) freezes a single valid set with no alternative distractors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) custom_variants: Option<Vec<Vec<super::skills::custom::OptionSnapshot>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) full_structure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) translation: Option<super::translation::TranslationExample>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) translation_variants: Vec<super::translation::TranslationExample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) follow_along: Option<crate::follow_along::source::TaskPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_word: Option<crate::wordlists::dto::CustomWord>,
    #[serde(default)]
    pub wordlist_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<crate::question_bank::learning::ChoiceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<structured::MultiSelectSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub multi_select_variants: Vec<structured::MultiSelectSnapshot>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub form_spelling: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spelling_phonetic: Option<String>,
    pub answers: Vec<String>,
    pub keys: Vec<String>,
    pub normalization_version: i16,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) alternatives: Vec<Candidate>,
    pub custom_item_id: Option<Uuid>,
    pub source_wordlist_id: Uuid,
    pub source_revision: i64,
    pub source_membership_id: Uuid,
    pub source_public_generation: Option<i64>,
    pub entry_id: Option<Uuid>,
    pub entry_archive_generation: Option<i64>,
    pub publication_id: Option<Uuid>,
    pub pos_id: Option<Uuid>,
    pub sense_id: Option<Uuid>,
    pub definition_id: Option<Uuid>,
    pub form_ids: Vec<Uuid>,
    pub unit_key: String,
    pub prompt: LearningPrompt,
    pub answer: AnswerSnapshot,
}
/// A replacement must preserve the word, part of speech, sense and original
/// wordlist membership. The same word can occur in several source lists.
pub(crate) type LearningTarget = (Uuid, Uuid, Uuid, Uuid);

impl Candidate {
    pub(crate) fn target(&self) -> Option<LearningTarget> {
        Some((
            self.entry_id?,
            self.pos_id?,
            self.sense_id?,
            self.source_membership_id,
        ))
    }
}

impl CandidatePool {
    pub(crate) fn restrict_targets(&mut self, targets: Option<&HashSet<LearningTarget>>) {
        if let Some(targets) = targets {
            self.candidates
                .retain(|c| c.target().is_some_and(|key| targets.contains(&key)));
        }
    }
}

pub struct LearningSource {
    pub wordlist_id: Uuid,
    pub revision: i64,
    pub membership_id: Uuid,
    pub public_generation: Option<i64>,
    pub entry_id: Uuid,
    pub archive_generation: i64,
    pub publication_id: Uuid,
    pub content: PublishedContentV3,
}
#[derive(Clone)]
pub struct CandidatePool {
    pub(crate) practice_supply: std::collections::BTreeMap<
        super::plans::dto::PracticeQuestionType,
        super::plans::readiness::TypeSupply,
    >,
    pub choice_preview: Option<super::plans::dto::ChoicePlanPreview>,
    pub choice_failures: std::collections::HashMap<String, String>,
    pub candidates: Vec<Candidate>,
    pub exclusions: LearningExclusions,
}
use crate::cefr::rank;
fn definition_level(d: &WordDefinitionV3) -> &str {
    match d {
        WordDefinitionV3::ZhDefinition { level, .. }
        | WordDefinitionV3::ZhSentence { level, .. }
        | WordDefinitionV3::EnDefinition { level, .. }
        | WordDefinitionV3::EnSentence { level, .. } => level,
    }
}
fn chinese(d: &WordDefinitionV3) -> bool {
    matches!(
        d,
        WordDefinitionV3::ZhDefinition { .. } | WordDefinitionV3::ZhSentence { .. }
    )
}
fn select_definition<'a>(
    definitions: &'a [WordDefinitionV3],
    level: &str,
) -> Option<&'a WordDefinitionV3> {
    let max = rank(level)?;
    let best = definitions
        .iter()
        .filter(|d| chinese(d))
        .filter_map(|d| rank(definition_level(d)))
        .filter(|r| *r <= max)
        .max()?;
    definitions
        .iter()
        .find(|d| rank(definition_level(d)) == Some(best) && chinese(d))
}
pub(crate) fn leaks(prompt: &str, key: &str) -> bool {
    // Latin word boundaries allow “cat” in “category” but reject “猫 cat / cat 猫”.
    let text = key_v1(prompt);
    static WORD_CHAR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[\p{Script=Latin}\p{Mark}\p{Number}]$").expect("Latin word boundary")
    });
    let word_char = |c: char| {
        let mut buffer = [0; 4];
        WORD_CHAR.is_match(c.encode_utf8(&mut buffer))
    };
    text.match_indices(key).any(|(i, _)| {
        text[..i].chars().next_back().is_none_or(|c| !word_char(c))
            && text[i + key.len()..]
                .chars()
                .next()
                .is_none_or(|c| !word_char(c))
    })
}
pub fn build_candidates(
    sources: &[LearningSource],
    context: &LearningContext,
) -> Result<CandidatePool, AppError> {
    build_with_policy(sources, context, false, false)
}

pub fn build_wordlist_candidates(
    sources: &[LearningSource],
    context: &LearningContext,
) -> Result<CandidatePool, AppError> {
    build_with_policy(sources, context, true, false)
}

/// Reading has its own oral prompt. A meaning can be pronounced even when
/// its written clue is too ambiguous for an independent spelling question.
pub(crate) fn class_reading_candidates(
    sources: &[LearningSource],
    context: &LearningContext,
    selections: &structured::MeaningSelections,
) -> Result<Vec<Candidate>, AppError> {
    let mut pool = build_with_policy(sources, context, false, true)?;
    let by_entry: std::collections::HashMap<_, _> =
        sources.iter().map(|s| (s.entry_id, s)).collect();
    pool.candidates.retain_mut(|c| {
        let Some(id) = c.entry_id else { return false };
        let Some(selected) = selections.get(&(c.source_wordlist_id, id)) else {
            return true;
        };
        if Some(selected.publication_id) != c.publication_id {
            return false;
        }
        let Some(sense) = by_entry[&id]
            .content
            .meanings
            .pos
            .iter()
            .find(|pos| Some(pos.pos_id) == c.pos_id)
            .and_then(|pos| pos.senses.iter().find(|sense| Some(sense.id) == c.sense_id))
        else {
            return false;
        };
        let Some((definition, text)) = structured::definitions(sense, &context.cefr_level)
            .into_iter()
            .filter_map(definition_text)
            .find(|(key, _)| selected.definition_ids.contains(key))
        else {
            return false;
        };
        c.definition_id = Some(definition);
        c.prompt.definition = text.to_owned();
        true
    });
    Ok(pool.candidates)
}

pub(super) fn definition_text(definition: &WordDefinitionV3) -> Option<(Uuid, &str)> {
    let (id, text) = match definition {
        WordDefinitionV3::ZhDefinition { id, content, .. }
        | WordDefinitionV3::ZhSentence { id, content, .. } => (*id, content.text()),
        WordDefinitionV3::EnDefinition { .. } | WordDefinitionV3::EnSentence { .. } => return None,
    };
    let text = text.trim();
    chinese_prompt(text).then_some((id, text))
}

pub(crate) fn chinese_prompt(text: &str) -> bool {
    static HAN: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\p{Script=Han}").expect("Han script"));
    HAN.is_match(text)
}

pub(crate) fn english_spelling(text: &str) -> bool {
    static LATIN: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\p{Script=Latin}").expect("Latin script"));
    static SPELLING: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[\p{Script=Latin}\p{Mark}\p{Number}\p{Punctuation}\p{Zs}+&#]+$")
            .expect("English spelling characters")
    });
    LATIN.is_match(text) && SPELLING.is_match(text)
}

pub(crate) fn valid_question(q: &super::repository::QuestionRow) -> bool {
    let Ok(answer) = AnswerSnapshot::deserialize(&q.answer_snapshot) else {
        return false;
    };
    valid_snapshot(q, &answer)
}

pub(super) fn valid_snapshot(q: &super::repository::QuestionRow, answer: &AnswerSnapshot) -> bool {
    let Ok(prompt) = LearningPrompt::deserialize(&q.prompt_snapshot) else {
        return false;
    };
    if answer.dictation.is_some() {
        return q.entry_id.is_some()
            && q.publication_id.is_some()
            && q.sense_id.is_some()
            && super::skills::dictation::valid(&prompt, answer);
    }
    if let Some(example) = &answer.translation {
        return answer.follow_along.is_none()
            && answer.choice.is_none()
            && answer.multi_select.is_none()
            && q.entry_id.is_some()
            && q.sense_id.is_some()
            && example
                .clues
                .first()
                .is_some_and(|clue| clue.text == prompt.definition && chinese_prompt(&clue.text))
            && !example.reference.trim().is_empty()
            && !example.target_forms.is_empty();
    }
    chinese_prompt(&prompt.definition)
        && !answer.answers.is_empty()
        && answer.answers.iter().all(|s| english_spelling(s))
        && !answer.keys.iter().any(|key| leaks(&prompt.definition, key))
        && answer.multi_select.as_ref().is_none_or(|multi| {
            answer.choice.is_none()
                && (multi.valid()
                    || (q.cycle_unit_id == Some(q.id)
                        && multi.list_scoped
                        && (2..=3).contains(&multi.options.len())
                        && multi
                            .options
                            .iter()
                            .all(|o| o.correct && chinese_prompt(&o.definition))))
                && multi.options.iter().filter(|o| o.correct).all(|o| {
                    Some(o.source.entry_id) == q.entry_id
                        && (multi.list_scoped || Some(o.source.pos_id) == q.pos_id)
                })
                && multi
                    .options
                    .iter()
                    .any(|o| o.correct && Some(o.source.sense_id) == q.sense_id)
        })
        && answer
            .choice
            .as_ref()
            .is_none_or(|choice| choice.options.iter().all(|o| english_spelling(&o.spelling)))
}

pub(super) fn build_with_policy(
    sources: &[LearningSource],
    context: &LearningContext,
    all_content: bool,
    structured: bool,
) -> Result<CandidatePool, AppError> {
    let mut pool = CandidatePool {
        practice_supply: Default::default(),
        choice_failures: Default::default(),
        choice_preview: None,
        candidates: vec![],
        exclusions: LearningExclusions::default(),
    };
    let mut seen = HashSet::new();
    for source in sources {
        for pos in &source.content.forms.pos {
            let Some(meanings) = source
                .content
                .meanings
                .pos
                .iter()
                .find(|m| m.pos_id == pos.pos_id)
            else {
                continue;
            };
            for sense in &meanings.senses {
                let unit_key = format!("{}:{}:{}", source.entry_id, pos.pos_id, sense.id);
                if !seen.insert(unit_key.clone()) {
                    continue;
                }
                if sense.depends_on_context && !all_content && !structured {
                    pool.exclusions.context_dependent += 1;
                    continue;
                }
                if (structured || context.cefr_level == "Pre-A1")
                    && !structured::within_level(&sense.level, &context.cefr_level)
                {
                    pool.exclusions.no_chinese_definition += 1;
                    continue;
                }
                let standard_definition = if structured {
                    structured::definitions(sense, &context.cefr_level)
                        .into_iter()
                        .find_map(definition_text)
                } else {
                    select_definition(&sense.definitions, &context.cefr_level)
                        .filter(|d| matches!(d, WordDefinitionV3::ZhDefinition { .. }))
                        .and_then(definition_text)
                };
                let selected = standard_definition.or_else(|| {
                    if !all_content || context.cefr_level == "Pre-A1" {
                        return None;
                    }
                    sense
                        .definitions
                        .iter()
                        .filter(|d| chinese(d))
                        .find_map(definition_text)
                });
                let Some((definition_id, text)) = selected else {
                    pool.exclusions.no_chinese_definition += 1;
                    continue;
                };
                let forms: Vec<_> = pos
                    .forms
                    .iter()
                    .filter(|form| {
                        allowed_form_senses(pos, &source.content.meanings, form.id)
                            .any(|s| s.id == sense.id)
                    })
                    .collect();
                let has_base = forms.iter().any(|f| f.form_type.as_str() == "base");
                let mut answer = AnswerSnapshot {
                    translation: None,
                    translation_variants: vec![],
                    custom_options: vec![],
                    custom_variants: None,
                    post_answer_form: false,
                    full_structure: None,
                    dictation: None,
                    custom_word: None,
                    wordlist_fallback: false,
                    follow_along: None,
                    choice: None,
                    multi_select: None,
                    multi_select_variants: vec![],
                    form_spelling: false,
                    spelling_phonetic: None,
                    answers: vec![],
                    keys: vec![],
                    normalization_version: ANSWER_NORMALIZATION_VERSION,
                };
                let mut form_ids = vec![];
                for form in forms.into_iter().filter(|f| {
                    !source.content.excluded_form_ids.contains(&f.id)
                        && ((all_content && !has_base) || f.form_type.as_str() == "base")
                }) {
                    for spelling in form
                        .regional_variants
                        .variants()
                        .into_iter()
                        .filter(|v| {
                            v.dialect == crate::lexicon::dto::Dialect::Common
                                || v.dialect.as_str()
                                    == if context.english_variant == "BrE" {
                                        "uk"
                                    } else {
                                        "us"
                                    }
                        })
                        .map(|v| v.spelling)
                    {
                        if let Some((display, key)) = normalize_answer_v1(spelling)
                            && english_spelling(&display)
                        {
                            form_ids.push(form.id);
                            if !answer.keys.contains(&key) {
                                answer.answers.push(display);
                                answer.keys.push(key);
                            }
                        }
                    }
                }
                form_ids.sort_unstable();
                form_ids.dedup();
                if answer.keys.is_empty() {
                    pool.exclusions.no_base_form += 1;
                    continue;
                }
                let mut contains_answer = answer.keys.iter().any(|key| leaks(text, key));
                let (definition_id, text) = if structured
                    && contains_answer
                    && let Some(safe) = structured::definitions(sense, &context.cefr_level)
                        .into_iter()
                        .filter_map(definition_text)
                        .find(|(_, text)| !answer.keys.iter().any(|key| leaks(text, key)))
                {
                    contains_answer = false;
                    safe
                } else {
                    (definition_id, text)
                };
                if contains_answer {
                    pool.exclusions.answer_in_prompt += 1;
                    continue;
                }
                answer.wordlist_fallback = sense.depends_on_context
                    || standard_definition.is_none()
                    || !has_base
                    || contains_answer;
                pool.candidates.push(Candidate {
                    alternatives: vec![],
                    custom_item_id: None,
                    source_wordlist_id: source.wordlist_id,
                    source_revision: source.revision,
                    source_membership_id: source.membership_id,
                    source_public_generation: source.public_generation,
                    entry_id: Some(source.entry_id),
                    entry_archive_generation: Some(source.archive_generation),
                    publication_id: Some(source.publication_id),
                    pos_id: Some(pos.pos_id),
                    sense_id: Some(sense.id),
                    definition_id: Some(definition_id),
                    form_ids,
                    unit_key,
                    prompt: LearningPrompt {
                        definition: text.to_owned(),
                        part_of_speech: pos.pos.clone(),
                    },
                    answer,
                });
            }
        }
    }
    Ok(pool)
}

pub fn custom_candidate(
    source: &super::repository::CustomSource,
    revision: i64,
    generation: Option<i64>,
) -> Result<Candidate, CustomExclusion> {
    let word = &source.custom_word.0;
    if !chinese_prompt(&word.definition) {
        return Err(CustomExclusion::NoChineseDefinition);
    }
    let (answer, key) = normalize_answer_v1(&display_v1(&word.word))
        .filter(|(answer, _)| english_spelling(answer))
        .ok_or(CustomExclusion::NoBaseForm)?;
    if leaks(&word.definition, &key) {
        return Err(CustomExclusion::AnswerInPrompt);
    }
    Ok(Candidate {
        alternatives: vec![],
        custom_item_id: Some(source.item_id),
        source_wordlist_id: source.wordlist_id,
        source_revision: revision,
        source_membership_id: source.learning_membership_id,
        source_public_generation: generation,
        entry_id: None,
        entry_archive_generation: None,
        publication_id: None,
        pos_id: None,
        sense_id: None,
        definition_id: None,
        form_ids: vec![],
        unit_key: format!("custom:{}:{}", source.wordlist_id, source.item_id),
        prompt: LearningPrompt {
            definition: word.definition.clone(),
            part_of_speech: String::new(),
        },
        answer: AnswerSnapshot {
            translation: None,
            translation_variants: vec![],
            custom_options: vec![],
            custom_variants: None,
            post_answer_form: false,
            full_structure: None,
            dictation: None,
            custom_word: Some(word.clone()),
            wordlist_fallback: true,
            follow_along: None,
            choice: None,
            multi_select: None,
            multi_select_variants: vec![],
            form_spelling: false,
            spelling_phonetic: None,
            answers: vec![answer],
            keys: vec![key],
            normalization_version: ANSWER_NORMALIZATION_VERSION,
        },
    })
}

#[derive(Debug)]
pub enum CustomExclusion {
    NoChineseDefinition,
    NoBaseForm,
    AnswerInPrompt,
}
impl CustomExclusion {
    pub fn record(self, exclusions: &mut LearningExclusions) {
        match self {
            Self::NoChineseDefinition => exclusions.no_chinese_definition += 1,
            Self::NoBaseForm => exclusions.no_base_form += 1,
            Self::AnswerInPrompt => exclusions.answer_in_prompt += 1,
        }
    }
}

pub(super) fn normalize_answer_v1(value: &str) -> Option<(String, String)> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let display = display_v1(value);
    if display.is_empty() || display.chars().count() > 200 {
        return None;
    }
    let key = key_v1(&display);
    Some((display, key))
}

pub fn grade_spelling(snapshot: &AnswerSnapshot, answer: &str) -> Result<(String, bool), AppError> {
    let normalize = match snapshot.normalization_version {
        1 => normalize_answer_v1,
        _ => {
            return Err(AppError::conflict(
                ErrorCode::LearningRunUnavailable,
                None,
                "判定版本不支持",
            ));
        }
    };
    // Bound raw input as well as normalized text to avoid unbounded whitespace submissions.
    if answer.chars().count() > 400 {
        return Err(AppError::bad_request(
            ErrorCode::InvalidRequestBody,
            "答案过长",
        ));
    }
    let (_, key) = normalize(answer).ok_or_else(|| {
        AppError::bad_request(
            ErrorCode::InvalidRequestBody,
            "答案不能为空、包含控制字符或超过 200 字",
        )
    })?;
    let correct = snapshot.keys.contains(&key);
    Ok((key, correct))
}
pub fn business_window(at: DateTime<Utc>) -> (NaiveDate, DateTime<Utc>, DateTime<Utc>) {
    // Shanghai has fixed UTC+08:00 for all supported learning dates; 04:00 is 20:00 UTC.
    let day = (at + Duration::hours(4)).date_naive();
    let start = day.and_hms_opt(0, 0, 0).expect("midnight").and_utc() - Duration::hours(4);
    (day, start, start + Duration::days(1))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direction_checks_accept_english_words_phrases_and_borrowed_spellings() {
        for text in [
            "apple",
            "don't",
            "ice cream",
            "café",
            "cafe\u{301}",
            "3-D",
            "C++",
            "B&B",
        ] {
            assert!(english_spelling(text), "{text}");
        }
        for text in ["苹果", "apple苹果", "123", "", "apple\n"] {
            assert!(!english_spelling(text), "{text}");
        }
        assert!(chinese_prompt("苹果；一种水果"));
        assert!(!chinese_prompt("a round fruit"));
    }
    #[test]
    fn multi_select_snapshot_survives_storage_roundtrip() {
        let frozen = serde_json::json!({
            "normalization_version": 1, "answers": ["draw"], "keys": ["draw"],
            "multi_select": {
                "structure_id": Uuid::nil(), "prompt": "to draw something",
                "highlight_start": 3, "highlight_end": 7,
                "options": []
            }
        });
        let restored: AnswerSnapshot = serde_json::from_value(frozen.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap()["multi_select"],
            frozen["multi_select"]
        );
    }

    #[test]
    fn boundary_and_exact_grading() {
        let before = "2026-10-07T19:59:59Z".parse().unwrap();
        let after = "2026-10-07T20:00:00Z".parse().unwrap();
        assert_eq!(business_window(before).0.to_string(), "2026-10-07");
        assert_eq!(business_window(after).0.to_string(), "2026-10-08");
        let snapshot = AnswerSnapshot {
            translation: None,
            translation_variants: vec![],
            custom_options: vec![],
            custom_variants: None,
            post_answer_form: false,
            full_structure: None,
            dictation: None,
            custom_word: None,
            wordlist_fallback: false,
            follow_along: None,
            choice: None,
            multi_select: None,
            multi_select_variants: vec![],
            form_spelling: false,
            spelling_phonetic: None,
            answers: vec!["don't".into()],
            keys: vec!["don't".into()],
            normalization_version: 1,
        };
        assert!(grade_spelling(&snapshot, "  ＤＯＮ’Ｔ  ").unwrap().1);
        assert!(!grade_spelling(&snapshot, "完全错误").unwrap().1);
        assert!(grade_spelling(&snapshot, "  ").is_err());
        assert!(grade_spelling(&snapshot, "a\nb").is_err());
        for (answer, expected_key) in [
            ("  It’s\u{3000}Well—Known  ", "it's well-known"),
            ("cafe\u{301}", "café"),
            ("ＣＥＮＴＥＲ", "center"),
        ] {
            let historical = AnswerSnapshot {
                translation: None,
                translation_variants: vec![],
                custom_options: vec![],
                custom_variants: None,
                post_answer_form: false,
                full_structure: None,
                dictation: None,
                custom_word: None,
                wordlist_fallback: false,
                follow_along: None,
                choice: None,
                multi_select: None,
                multi_select_variants: vec![],
                form_spelling: false,
                spelling_phonetic: None,
                answers: vec![expected_key.into()],
                keys: vec![expected_key.into()],
                normalization_version: 1,
            };
            assert_eq!(
                grade_spelling(&historical, answer).unwrap(),
                (expected_key.to_owned(), true)
            );
        }
        assert!(grade_spelling(&snapshot, &"a".repeat(200)).is_ok());
        assert!(grade_spelling(&snapshot, &"a".repeat(201)).is_err());
        assert!(grade_spelling(&snapshot, &format!("{}a", " ".repeat(399))).is_ok());
        assert!(grade_spelling(&snapshot, &format!("{}a", " ".repeat(400))).is_err());
        assert!(grade_spelling(&snapshot, &"ﬃ".repeat(67)).is_err());
        let unsupported = AnswerSnapshot {
            normalization_version: 2,
            ..snapshot
        };
        assert_eq!(
            grade_spelling(&unsupported, "don't").unwrap_err().code(),
            ErrorCode::LearningRunUnavailable
        );
        assert!(leaks("猫 cat", "cat"));
        assert!(leaks("cat×示例", "cat"));
        assert!(leaks(&format!("{} ＣＡＴ", "中".repeat(201)), "cat"));
        assert!(leaks("换行\nＤＯＮ’Ｔ", "don't"));
        assert!(!leaks("类别 category", "cat"));
    }
}

#[test]
fn pre_a1_order_and_unknown_levels() {
    let levels = ["Pre-A1", "A1", "A2", "B1", "B2", "C1", "C2"];
    for (i, a) in levels.iter().enumerate() {
        for (j, b) in levels.iter().enumerate() {
            assert_eq!(structured::within_level(a, b), i <= j, "{a} / {b}");
        }
        assert!(!structured::within_level("bad", a));
        assert!(!structured::within_level(a, "unknown"));
    }
}
