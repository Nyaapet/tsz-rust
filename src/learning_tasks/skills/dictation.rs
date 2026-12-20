//! Derive dictation only from approved, published sentence recordings.
//! The unmasked sentence, its answer and media identity stay on the server.
use crate::{
    dictionary::service::{generated_audio, playable_audio},
    error::AppError,
    learning_tasks::{
        dto::{LearningContext, LearningPrompt},
        question::{
            ANSWER_NORMALIZATION_VERSION, AnswerSnapshot, Candidate, LearningSource,
            definition_text, english_spelling, leaks, normalize_answer_v1,
            structured::{MeaningSelections, within_level},
        },
        repository::Tx,
    },
    lexicon::{
        dto::{Dialect, VoiceProfileV3, WordDefinitionV3, WordPosFormsV3},
        published::{PublishedContentV3, allowed_form_senses},
    },
    platform::text::key_v1,
    speech::locale::AccentGroup,
};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub(crate) struct DictationSnapshot {
    pub material_id: Uuid,
    pub asset_id: Uuid,
    pub sentence_id: Uuid,
    pub accent: String,
}

#[derive(sqlx::FromRow)]
struct Material {
    id: Uuid,
    publication_id: Uuid,
    sense_id: Uuid,
    sentence_id: Uuid,
    asset_id: Uuid,
    sentence: String,
    answer: String,
    min_level: String,
    sentence_level: String,
    locale: String,
    profile: Json<VoiceProfileV3>,
}

impl Material {
    fn snapshot(&self, accent: &str) -> DictationSnapshot {
        DictationSnapshot {
            material_id: self.id,
            asset_id: self.asset_id,
            sentence_id: self.sentence_id,
            accent: accent.into(),
        }
    }
}

// Preview and replay must agree on the exact variant. A different recording of
// the same word cannot replace a missing or retired sentence.
async fn eligible(
    tx: &mut Tx<'_>,
    publications: &[Uuid],
    accent: &str,
) -> Result<Vec<Material>, AppError> {
    let (locale, group, dialect) = match accent {
        "uk" => ("en-GB", AccentGroup::Uk, Dialect::Uk),
        "us" => ("en-US", AccentGroup::Us, Dialect::Us),
        _ => return Ok(vec![]),
    };
    let mut materials = sqlx::query_as::<_, Material>(
        r#"SELECT m.id, m.publication_id, m.sense_id, m.sentence_id, m.asset_id,
                  m.sentence, m.answer, m.min_level, v->>'level' AS sentence_level,
                  v->>'locale' AS locale, v->'voice_profile' AS profile
           FROM learning_dictation_materials m
           JOIN lexicon_next.publications p ON p.id=m.publication_id
           JOIN lexicon_next.publication_audio_references ref
             ON ref.publication_id=m.publication_id AND ref.asset_id=m.asset_id
           JOIN lexicon.audio_generations ag ON ag.asset_id=m.asset_id AND ag.state='ready'
           CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'sentence_resources') sr
           CROSS JOIN LATERAL jsonb_array_elements(sr#>'{draft,variants}') v
           WHERE m.publication_id=ANY($1) AND m.enabled AND m.accent=$2
             AND sr->>'id'=m.sentence_id::text AND v->>'locale' IN ('en',$3)
             AND btrim(v#>>'{content,text}')=m.sentence
             AND btrim(ag.resolved_content->>'text')=m.sentence
             AND v->'voice_profile' IS NOT NULL
             AND EXISTS (SELECT FROM jsonb_array_elements(p.snapshot#>'{draft,senses}') s
                         WHERE s->>'id'=m.sense_id::text
                           AND s->'sentence_ids' ? m.sentence_id::text)
           ORDER BY m.id"#,
    )
    .bind(publications)
    .bind(accent)
    .bind(locale)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;

    let mut audio = vec![];
    for m in &materials {
        // Key the temporary playback candidates by the material, not just
        // sentence, to avoid sharing a successful check across publications.
        let side = if m.locale == "en" {
            Dialect::Common
        } else {
            dialect
        };
        let mut choices = Vec::new();
        generated_audio(&mut choices, m.id, side, Some(&m.profile.0));
        audio.extend(choices.into_iter().filter(|a| a.asset_id == m.asset_id));
    }
    let available: HashSet<_> = playable_audio(tx, audio)
        .await?
        .into_iter()
        .filter(|a| a.accent_group == group)
        .map(|a| a.target_id)
        .collect();
    materials.retain(|m| available.contains(&m.id));
    Ok(materials)
}

pub(crate) async fn playable_batch(
    tx: &mut Tx<'_>,
    publications: &[Uuid],
    accent: &str,
) -> Result<HashSet<(Uuid, DictationSnapshot)>, AppError> {
    Ok(eligible(tx, publications, accent)
        .await?
        .into_iter()
        .map(|m| (m.publication_id, m.snapshot(accent)))
        .collect())
}

fn mask(sentence: &str, answer: &str) -> Option<String> {
    if sentence.contains("____") || !english_spelling(answer) {
        return None;
    }
    let blank = super::spelling::masked(sentence, answer)?;
    (blank.chars().any(|ch| ch.is_ascii_alphabetic()) && !leaks(&blank, &key_v1(answer)))
        .then_some(blank)
}

fn matching_form(
    content: &PublishedContentV3,
    pos: &WordPosFormsV3,
    sense_id: Uuid,
    dialect: Dialect,
    key: &str,
) -> Option<Uuid> {
    pos.forms
        .iter()
        .find(|f| {
            !content.excluded_form_ids.contains(&f.id)
                && allowed_form_senses(pos, &content.meanings, f.id).any(|s| s.id == sense_id)
                && f.regional_variants.variants().iter().any(|v| {
                    (v.dialect == dialect || v.dialect == Dialect::Common)
                        && key_v1(v.spelling) == key
                })
        })
        .map(|f| f.id)
}

/// Static part of candidate selection before spending on a new recording.
/// Level and wordlist selections still apply when a particular student practises.
pub(crate) fn supports_answer(
    content: &PublishedContentV3,
    sense_id: Uuid,
    dialect: Dialect,
    sentence: &str,
    answer: &str,
) -> bool {
    let Some((target, key)) = normalize_answer_v1(answer) else {
        return false;
    };
    if mask(sentence, &target).is_none() {
        return false;
    }
    content.forms.pos.iter().any(|pos| {
        content
            .meanings
            .pos
            .iter()
            .filter(|m| m.pos_id == pos.pos_id)
            .flat_map(|m| &m.senses)
            .any(|sense| {
                sense.id == sense_id
                    && !sense.depends_on_context
                    && within_level(&sense.level, "C2")
                    && sense.definitions.iter().any(|d| {
                        let WordDefinitionV3::ZhDefinition { level, .. } = d else {
                            return false;
                        };
                        within_level(level, "C2") && definition_text(d).is_some()
                    })
                    && matching_form(content, pos, sense.id, dialect, &key).is_some()
            })
    })
}

pub(crate) fn valid(prompt: &LearningPrompt, answer: &AnswerSnapshot) -> bool {
    let ([target], [key], Some(text), Some(snapshot)) = (
        &answer.answers[..],
        &answer.keys[..],
        &answer.full_structure,
        &answer.dictation,
    ) else {
        return false;
    };
    answer.normalization_version == ANSWER_NORMALIZATION_VERSION
        && answer.translation.is_none()
        && answer.choice.is_none()
        && answer.follow_along.is_none()
        && answer.multi_select.is_none()
        && answer.custom_word.is_none()
        && !answer.form_spelling
        && answer.spelling_phonetic.is_none()
        && matches!(snapshot.accent.as_str(), "uk" | "us")
        && !snapshot.material_id.is_nil()
        && !snapshot.sentence_id.is_nil()
        && !snapshot.asset_id.is_nil()
        && key_v1(target) == *key
        && mask(text, target).as_deref() == Some(prompt.definition.as_str())
}

pub(crate) async fn candidates(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    ctx: &LearningContext,
    selections: &MeaningSelections,
) -> Result<Vec<Candidate>, AppError> {
    let (accent, dialect) = match ctx.english_variant.as_str() {
        "BrE" => ("uk", Dialect::Uk),
        "AmE" => ("us", Dialect::Us),
        _ => return Ok(vec![]),
    };
    let publications: Vec<_> = sources.iter().map(|s| s.publication_id).collect();
    let mut by_sense: HashMap<_, Vec<_>> = HashMap::new();
    for m in eligible(tx, &publications, accent).await? {
        if within_level(&m.min_level, &ctx.cefr_level)
            && within_level(&m.sentence_level, &ctx.cefr_level)
        {
            by_sense
                .entry((m.publication_id, m.sense_id))
                .or_default()
                .push(m);
        }
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for source in sources {
        let selection = selections.get(&(source.wordlist_id, source.entry_id));
        if selection.is_some_and(|s| s.publication_id != source.publication_id) {
            continue;
        }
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
                let Some(materials) = by_sense.get(&(source.publication_id, sense.id)) else {
                    continue;
                };
                if sense.depends_on_context || !within_level(&sense.level, &ctx.cefr_level) {
                    continue;
                }
                let Some(definition_id) = sense
                    .definitions
                    .iter()
                    .filter_map(|d| {
                        let WordDefinitionV3::ZhDefinition { level, .. } = d else {
                            return None;
                        };
                        let (id, _) = definition_text(d)?;
                        (within_level(level, &ctx.cefr_level)
                            && selection.is_none_or(|s| s.definition_ids.contains(&id)))
                        .then_some(id)
                    })
                    .min()
                else {
                    continue;
                };
                for m in materials {
                    let Some((target, key)) = normalize_answer_v1(&m.answer) else {
                        continue;
                    };
                    let Some(blank) = mask(&m.sentence, &target) else {
                        continue;
                    };
                    let Some(form_id) =
                        matching_form(&source.content, pos, sense.id, dialect, &key)
                    else {
                        continue;
                    };
                    if !seen.insert((key_v1(&blank), key.clone())) {
                        continue;
                    }
                    result.push(Candidate {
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
                        form_ids: vec![form_id],
                        unit_key: format!(
                            "{}:{}:{}:example:{}",
                            source.entry_id, pos.pos_id, sense.id, m.sentence_id
                        ),
                        prompt: LearningPrompt {
                            definition: blank,
                            part_of_speech: pos.pos.clone(),
                        },
                        answer: AnswerSnapshot {
                            dictation: Some(m.snapshot(accent)),
                            full_structure: Some(m.sentence.clone()),
                            translation: None,
                            translation_variants: vec![],
                            custom_options: vec![],
                            custom_variants: vec![],
                            post_answer_form: false,
                            custom_word: None,
                            wordlist_fallback: false,
                            follow_along: None,
                            choice: None,
                            multi_select: None,
                            multi_select_variants: vec![],
                            form_spelling: false,
                            spelling_phonetic: None,
                            answers: vec![target],
                            keys: vec![key],
                            normalization_version: ANSWER_NORMALIZATION_VERSION,
                        },
                    });
                }
            }
        }
    }
    Ok(result)
}

#[test]
fn dictation_rejects_empty_and_ambiguous_clues() {
    assert_eq!(
        mask("Please look after my dog.", "look after").as_deref(),
        Some("Please ____ my dog.")
    );
    for text in [
        "Look after!",
        "look after / look after",
        "look after____",
        "____ look after us",
    ] {
        assert_eq!(mask(text, "look after"), None, "{text}");
    }
}

#[test]
fn dictation_snapshot_requires_same_hidden_answer_and_supported_grader() {
    use crate::learning_tasks::question::grade_spelling;
    let mut snapshot: AnswerSnapshot = serde_json::from_value(serde_json::json!({
        "dictation": {
            "material_id":Uuid::now_v7(),"asset_id":Uuid::now_v7(),
            "sentence_id":Uuid::now_v7(),"accent":"us"
        },
        "normalization_version":1,
        "answers":["made a mistake"],"keys":["made a mistake"],
        "full_structure":"He made a mistake yesterday."
    }))
    .unwrap();
    let prompt = LearningPrompt {
        definition: "He ____ yesterday.".into(),
        part_of_speech: "verb".into(),
    };
    assert!(valid(&prompt, &snapshot));
    assert!(grade_spelling(&snapshot, "  MADE  a mistake ").unwrap().1);
    assert!(!grade_spelling(&snapshot, "make a mistake").unwrap().1);
    assert!(
        !grade_spelling(&snapshot, "He made a mistake yesterday.")
            .unwrap()
            .1
    );
    snapshot.normalization_version = 2;
    assert!(!valid(&prompt, &snapshot));
    snapshot.normalization_version = 1;
    snapshot.full_structure = Some("He made a mistake today.".into());
    assert!(!valid(&prompt, &snapshot));
}
