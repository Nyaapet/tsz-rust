//! Convert one immutable Agent scope into a fill-only, serializable save plan.
use super::{
    dialect_pairs::{NextDialectChange, NextDialectUsage},
    generation::*,
    language,
    model::{
        NextDefinition, NextDefinitionStyle, NextEntry, NextEquivalent, NextGrammarStructure,
        NextSense, NextSenseGroup, SaveNextDraft,
    },
    sentence_model::{
        NextSentence, NextSentenceDraftChange, NextSentenceTranslation,
        NextSentenceTranslationStyle, NextSentenceVariant,
    },
};
use crate::{error::AppError, lexicon::dto::RichTextV3};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
pub(super) struct Basis {
    pub entry: NextEntry,
    pub lifecycle: i64,
    // Private to the audio stage. Keep pre-audio run fingerprints unchanged.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub verified_audio: BTreeSet<String>,
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value).map_err(AppError::internal)
}

fn limit(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && language::text(text, max).is_ok()
}
fn key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn rich(text: &str) -> Result<RichTextV3, AppError> {
    decode(json!({"version":2,"text":text,"annotations":[]}))
}
fn level(value: &str) -> bool {
    matches!(value, "A1" | "A2" | "B1" | "B2" | "C1" | "C2")
}

fn origins(entry: &NextEntry, medium: &str) -> Vec<(Uuid, NextAgentSenseContext)> {
    entry
        .draft
        .senses
        .iter()
        .filter_map(|sense| {
            let pos = sense.part_of_speech.clone()?;
            let gloss = sense
                .definitions
                .iter()
                .find(|d| d.locale == medium && !d.text.trim().is_empty())
                .or_else(|| sense.definitions.iter().find(|d| !d.text.trim().is_empty()))
                .map(|d| d.text.as_str())
                .or_else(|| {
                    sense
                        .equivalents
                        .iter()
                        .find(|d| !d.text.trim().is_empty())
                        .map(|d| d.text.as_str())
                });
            if gloss.is_none()
                && sense.sentence_ids.iter().flatten().next().is_none()
                && sense.relations.iter().flatten().next().is_none()
            {
                return None;
            }
            Some((
                sense.id,
                NextAgentSenseContext {
                    pos,
                    gloss: gloss.unwrap_or("").chars().take(500).collect(),
                    equivalent_words: vec![],
                },
            ))
        })
        .collect()
}

fn untranslated<'a>(
    entry: &'a NextEntry,
    actor: Uuid,
    target: &str,
    medium: &str,
) -> Vec<(&'a NextSentence, &'a NextSentenceVariant)> {
    entry
        .sentence_resources
        .iter()
        .flatten()
        .filter(|row| row.owner_id == actor)
        .filter_map(|row| {
            row.draft
                .variants
                .iter()
                .find(|v| v.locale == target)
                .map(|variant| (row, variant))
        })
        .filter(|(_, v)| {
            limit(v.content.text(), 500)
                && !v
                    .translations
                    .iter()
                    .any(|t| t.locale == medium && !t.content.text().trim().is_empty())
        })
        .take(50)
        .collect()
}

/// Associate the exact untranslated sentence order with the Agent's existing sense indexes.
pub(super) fn example_sense_hints(
    basis: &Basis,
    actor: Uuid,
    target: &str,
    medium: &str,
) -> Vec<Value> {
    let entry = &basis.entry;
    let senses = origins(entry, medium);
    let linked: std::collections::HashMap<_, _> = entry
        .draft
        .senses
        .iter()
        .map(|sense| (sense.id, &sense.sentence_ids))
        .collect();
    untranslated(entry, actor, target, medium)
        .iter()
        .enumerate()
        .filter_map(|(example, (sentence, _))| {
            let indexes: Vec<_> = senses
                .iter()
                .enumerate()
                .filter(|(_, (id, _))| linked[id].iter().flatten().any(|id| *id == sentence.id))
                .map(|(index, _)| index)
                .collect();
            (!indexes.is_empty()).then(|| json!({"example":example,"senses":indexes}))
        })
        .collect()
}

pub(super) fn input(
    basis: &Basis,
    actor: Uuid,
    run_id: Uuid,
    target: &str,
    medium: &str,
) -> Result<NextAgentInput, AppError> {
    let entry = &basis.entry;
    let bytes = serde_json::to_vec(&(basis, run_id, target, medium)).map_err(AppError::internal)?;
    let snapshot_id = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    use NextAgentSection::*;
    Ok(NextAgentInput {
        run_id,
        base_revision: entry.revision,
        snapshot_id,
        headword: entry.draft.headword.clone(),
        target: target.into(),
        sections: vec![
            Forms,
            Senses,
            Groups,
            Grammar,
            Definitions,
            Equivalents,
            Relations,
            Dialect,
            Examples,
            Translations,
        ],
        existing_pos: entry
            .draft
            .form_editor
            .iter()
            .flat_map(|editor| editor.pos.iter().map(|row| row.pos.clone()))
            .collect(),
        examples: untranslated(entry, actor, target, medium)
            .into_iter()
            .map(|(_, v)| v.content.text().into())
            .collect(),
        senses: origins(entry, medium)
            .into_iter()
            .map(|(_, row)| row)
            .collect(),
        example_options: None,
        studio_instructions: None,
        force_refresh: false,
    })
}

fn definition(sense: &mut NextSense, locale: &str, value: &str) {
    if !limit(value, 5000)
        || sense.definitions.iter().any(|d| {
            (d.locale == locale || (locale.starts_with("en-") && d.locale == "en"))
                && !d.text.trim().is_empty()
        })
    {
        return;
    }
    if let Some(blank) = sense.definitions.iter_mut().find(|d| {
        d.locale == locale
            && d.content.is_none()
            && d.audio_assets.is_empty()
            && d.voice_profile.is_none()
            && d.text.trim().is_empty()
    }) {
        blank.text = value.trim().into();
        return;
    }
    sense.definitions.push(NextDefinition {
        associations: None,
        id: Uuid::now_v7(),
        locale: locale.into(),
        text: value.trim().into(),
        style: NextDefinitionStyle::Definition,
        level: sense.level.clone(),
        grammar_unbound: None,
        content: None,
        voice_profile: None,
        audio_assets: vec![],
        grammar_structure_id: None,
    });
}

fn bind_grammar(
    grammars: &mut Vec<NextGrammarStructure>,
    sense: &mut NextSense,
    row: &NextAgentGrammar,
    catalog: &Value,
    target: &str,
    other: &str,
) -> Result<Option<Uuid>, AppError> {
    let options = catalog.get(&row.pos).and_then(Value::as_array);
    let sub_pos = row.sub_pos.as_deref();
    let valid = match sub_pos {
        Some(code) => options.is_some_and(|rows| rows.iter().any(|row| row["code"] == code)),
        None => options.is_none_or(Vec::is_empty),
    };
    if !valid
        || sense.part_of_speech.as_deref() != Some(&row.pos)
        || sense
            .sub_pos
            .as_deref()
            .filter(|code| !code.is_empty())
            .is_some_and(|code| Some(code) != sub_pos)
        || !limit(&row.pattern, 500)
    {
        return Ok(None);
    }
    let other_pattern = row
        .other_pattern
        .as_deref()
        .filter(|value| limit(value, 500))
        .map(str::trim);
    let pattern = row.pattern.trim();
    let variants = match other_pattern {
        Some(text) if text == pattern => vec![("en", pattern)],
        Some(text) => {
            let mut variants = vec![(target, pattern), (other, text)];
            variants.sort_unstable_by_key(|(locale, _)| *locale);
            variants
        }
        // Publish still requires the second variant. Keep the supported structure and category.
        None => vec![(target, pattern)],
    };
    let id = if let Some(saved) = grammars.iter().find(|g| {
        g.part_of_speech == row.pos
            && g.sub_pos.as_deref().filter(|code| !code.is_empty()) == sub_pos
            && g.variants.len() == variants.len()
            && variants.iter().all(|(locale, pattern)| {
                g.variants
                    .iter()
                    .any(|v| v.locale == *locale && key(v.content.text()) == key(pattern))
            })
    }) {
        saved.id
    } else {
        let id = Uuid::now_v7();
        let variants = variants
            .iter()
            .map(|(locale, pattern)| {
                Ok(json!({"id":Uuid::now_v7(),"locale":locale,"content":rich(pattern)?}))
            })
            .collect::<Result<Vec<_>, AppError>>()?;
        grammars.push(decode(
            json!({"id":id,"part_of_speech":row.pos,"sub_pos":sub_pos,"variants":variants}),
        )?);
        id
    };
    if let Some(code) = sub_pos {
        sense.sub_pos = Some(code.into());
    }
    Ok(Some(id))
}

fn form_variant(spelling: &str, phonetic: &str, is_regular: bool) -> (Value, Value) {
    let slot = Uuid::now_v7();
    let pron = Uuid::now_v7();
    // Dictionary IPA is a suggestion; never claim it is the selected actual reading.
    let readings = if limit(phonetic, 200) {
        vec![json!({"id":pron,"dict_phonetic":phonetic,"actual_pron":"","style":"citation"})]
    } else {
        vec![]
    };
    let refs = if readings.is_empty() {
        vec![]
    } else {
        vec![json!({"id":Uuid::now_v7(),"content_slot_id":pron})]
    };
    (
        json!({"id":slot,"spelling":spelling,"origin":"manual","pronunciations":readings}),
        json!({"id":Uuid::now_v7(),"content_slot_id":slot,"is_regular":is_regular,"pronunciations":refs}),
    )
}

fn fill_forms(
    draft: &mut super::model::NextDraft,
    result: &NextAgentResult,
    catalog: &Value,
) -> Result<(), AppError> {
    use crate::lexicon::dto::{SharedFormsFormatV3, SharedFormsStepContentV3};
    for pos in &result.proposals.forms {
        let Some(allowed) = catalog.get(&pos.pos).and_then(Value::as_array) else {
            continue;
        };
        if draft
            .form_editor
            .as_ref()
            .is_some_and(|editor| editor.pos.iter().any(|row| row.pos == pos.pos))
        {
            continue;
        }
        let mut types = BTreeSet::new();
        let mut forms = Vec::new();
        let mut contents = Vec::new();
        let mut members = Vec::new();
        for form in &pos.forms {
            if !allowed.iter().any(|v| v == &form.form_type)
                || !limit(&form.uk.spelling, 200)
                || !limit(&form.us.spelling, 200)
                || !types.insert(form.form_type.as_str())
            {
                continue;
            }
            let content = Uuid::now_v7();
            let id = Uuid::now_v7();
            let (uk, ukref) =
                form_variant(&form.uk.spelling, &form.uk.dict_phonetic, form.is_regular);
            let (us, usref) =
                form_variant(&form.us.spelling, &form.us.dict_phonetic, form.is_regular);
            contents.push(decode(json!({"id":content,"dialect_rules":{"spelling_mode":"distinguish","phonetic_mode":"distinguish"},"regional_variants":{"mode":"uk_us","uk":uk,"us":us}}))?);
            forms.push(json!({"id":id,"form_type":form.form_type,"content_id":content,"regional_bindings":{"mode":"uk_us","uk":ukref,"us":usref}}));
            members.push(json!({"id":Uuid::now_v7(),"form_id":id}));
        }
        if !types.contains("base") {
            continue;
        }
        let editor = draft
            .form_editor
            .get_or_insert_with(|| SharedFormsStepContentV3 {
                forms_format: SharedFormsFormatV3::SharedV1,
                contents: vec![],
                pos: vec![],
            });
        editor.contents.extend(contents);
        editor.pos.push(decode(json!({"pos_id":Uuid::now_v7(),"pos":pos.pos,"forms":forms,"form_groups":[{"id":Uuid::now_v7(),"is_regular":pos.forms.iter().all(|f|f.is_regular),"scope":"general","members":members}]}))?);
    }
    Ok(())
}

fn translations(
    result: &NextAgentResult,
    index: usize,
    medium: &str,
) -> Result<Vec<NextSentenceTranslation>, AppError> {
    let mut seen = BTreeSet::new();
    result
        .proposals
        .translations
        .iter()
        .filter(|row| row.example == index && limit(&row.text, 5000) && seen.insert(key(&row.text)))
        .map(|row| {
            Ok(NextSentenceTranslation {
                id: Uuid::now_v7(),
                locale: medium.into(),
                style: NextSentenceTranslationStyle::BalancedFluency,
                content: rich(&row.text)?,
                metadata: None,
            })
        })
        .collect()
}

pub(super) fn fill(
    basis: &Basis,
    actor: Uuid,
    target: &str,
    medium: &str,
    wire: &Value,
    result: &NextAgentResult,
) -> Result<SaveNextDraft, AppError> {
    let entry = &basis.entry;
    let catalog = &wire["scope"]["catalog"];
    let resource = entry.sentence_resources.as_deref().unwrap_or_default();
    let mut draft = entry.draft.clone();
    fill_forms(&mut draft, result, catalog)?;
    let origins = origins(entry, medium);
    let mut ids: Vec<_> = origins.iter().map(|(id, _)| Some(*id)).collect();
    for row in &result.proposals.senses {
        // Invalid/skipped rows still occupy the original Agent index.
        if catalog.get(&row.pos).is_none() || !limit(&row.gloss, 5000) || !level(&row.level) {
            ids.push(None);
            continue;
        }
        let mut candidates = origins
            .iter()
            .filter(|(_, s)| s.pos == row.pos && key(&s.gloss) == key(&row.gloss));
        if let Some((id, _)) = candidates.next() {
            // A repeated gloss does not disambiguate different editorial meanings.
            // Keep the index but don't bind its downstream proposals.
            ids.push(candidates.next().is_none().then_some(*id));
            continue;
        }
        if let Some(sense) = draft.senses.iter().find(|s| {
            s.part_of_speech.as_deref() == Some(&row.pos)
                && !ids.contains(&Some(s.id))
                && s.definitions.iter().all(|d| {
                    d.text.trim().is_empty() && d.content.is_none() && d.audio_assets.is_empty()
                })
                && s.equivalents.iter().all(|e| e.text.trim().is_empty())
                && s.sentence_ids.iter().flatten().next().is_none()
                && s.relations.iter().flatten().next().is_none()
        }) {
            ids.push(Some(sense.id));
            continue;
        }
        let id = Uuid::now_v7();
        draft.senses.push(decode(json!({"id":id,"part_of_speech":row.pos,"level":row.level,"definitions":[],"equivalents":[]}))?);
        ids.push(Some(id));
    }
    let by_index = |index: usize| ids.get(index).copied().flatten();
    let other = if target == "en-GB" { "en-US" } else { "en-GB" };
    let mut defined = BTreeSet::new();
    for row in &result.proposals.definitions {
        let Some(sense) = draft
            .senses
            .iter_mut()
            .find(|s| Some(s.id) == by_index(row.sense))
        else {
            continue;
        };
        if !defined.insert(sense.id) {
            continue;
        }
        let grammars = draft.grammar_structures.get_or_insert_with(Vec::new);
        let grammar_id = match row
            .grammar
            .and_then(|index| result.proposals.grammar.get(index))
        {
            Some(grammar) => bind_grammar(
                grammars,
                sense,
                grammar,
                &wire["scope"]["grammar_sub_pos"],
                target,
                other,
            )?,
            None => None,
        };
        let other_english = row.other_english.as_deref().unwrap_or_default();
        if row.english.trim() == other_english.trim()
            && !sense
                .definitions
                .iter()
                .any(|d| matches!(d.locale.as_str(), "en-GB" | "en-US"))
        {
            definition(sense, "en", &row.english);
        } else {
            definition(sense, target, &row.english);
            definition(sense, other, other_english);
        }
        definition(sense, medium, &row.explanation);
        if let Some(id) = grammar_id {
            for definition in &mut sense.definitions {
                if (matches!(definition.locale.as_str(), "en" | "en-GB" | "en-US")
                    || definition.locale == medium)
                    && !definition.text.trim().is_empty()
                    && definition.grammar_structure_id.is_none()
                    && definition.grammar_unbound != Some(true)
                {
                    definition.grammar_structure_id = Some(id);
                }
            }
        }
    }
    for (offset, row) in result.proposals.senses.iter().enumerate() {
        if let Some(sense) = draft
            .senses
            .iter_mut()
            .find(|s| Some(s.id) == by_index(origins.len() + offset))
        {
            definition(sense, medium, &row.gloss);
            if sense.level.is_none() && level(&row.level) {
                sense.level = Some(row.level.clone());
            }
        }
    }
    for row in &result.proposals.groups {
        let Some(sense) = draft
            .senses
            .iter_mut()
            .find(|s| Some(s.id) == by_index(row.sense) && s.sense_group_id.is_none())
        else {
            continue;
        };
        if !limit(&row.name_zh, 200) || !limit(&row.name_en, 200) {
            continue;
        }
        let groups = draft.sense_groups.get_or_insert_with(Vec::new);
        let id = if let Some(group) = groups
            .iter()
            .find(|g| g.name_zh == row.name_zh && g.name_en == row.name_en)
        {
            group.id
        } else {
            let id = Uuid::now_v7();
            groups.push(NextSenseGroup {
                id,
                name_zh: row.name_zh.clone(),
                name_en: row.name_en.clone(),
                subtitle_zh: None,
                subtitle_en: None,
            });
            id
        };
        sense.sense_group_id = Some(id);
    }
    for row in &result.proposals.equivalents {
        let Some(sense) = draft
            .senses
            .iter_mut()
            .find(|s| Some(s.id) == by_index(row.sense))
        else {
            continue;
        };
        if limit(&row.word, 200)
            && !sense.no_equivalents.iter().any(|locale| locale == medium)
            && !sense
                .equivalents
                .iter()
                .any(|e| e.locale == medium && key(&e.text) == key(&row.word))
        {
            sense.equivalents.push(NextEquivalent {
                id: Uuid::now_v7(),
                locale: medium.into(),
                text: row.word.clone(),
                metadata: None,
            });
        }
    }
    for row in &result.proposals.relations {
        let Some(sense) = draft
            .senses
            .iter_mut()
            .find(|s| Some(s.id) == by_index(row.sense))
        else {
            continue;
        };
        if !matches!(row.kind.as_str(), "synonym" | "antonym" | "derivative")
            || !limit(&row.word, 200)
            || key(&row.word) == key(&draft.headword)
            || !(0.0..=100.0).contains(&row.score)
        {
            continue;
        }
        let relations = sense.relations.get_or_insert_with(Vec::new);
        if relations.iter().any(|r| {
            r.relation == row.kind
                && (r.target_word_id.is_some()
                    || r.pending_target_headword
                        .as_deref()
                        .is_some_and(|word| key(word) == key(&row.word)))
        }) {
            continue;
        }
        relations.push(crate::lexicon::dto::WordRelationWritableV3 {
            id: Uuid::now_v7(),
            relation: row.kind.clone(),
            target_word_id: None,
            target_sense_id: None,
            pending_target_headword: Some(row.word.clone()),
            pending_target_gloss: limit(&row.gloss, 5000).then(|| row.gloss.clone()),
            score: row.score.to_string(),
        });
    }
    let mut dialect_changes = Vec::new();
    let mut seen = BTreeSet::new();
    for row in &result.proposals.dialect {
        if let Some(id) = by_index(row.sense)
            && row.usage != NextDialectUsage::General
            && seen.insert(id)
            && !entry.draft.senses.iter().any(|s| s.id == id)
            && result.sources.iter().any(|source| {
                source.status == "found"
                    && !row.evidence.trim().is_empty()
                    && source.locator == row.source_locator
                    && source.excerpt.contains(&row.evidence)
            })
        {
            dialect_changes.push(NextDialectChange {
                sense_id: id,
                usage: row.usage,
                no_equivalent: false,
                note: String::new(),
                target: None,
                previous_target_revision: None,
            });
        }
    }
    let existing = untranslated(entry, actor, target, medium);
    let mut sentence_changes = Vec::new();
    for (i, (sentence, variant)) in existing.iter().enumerate() {
        let added = translations(result, i, medium)?;
        if added.is_empty() {
            continue;
        }
        let mut variant = (*variant).clone();
        // The write API accepts only this medium and merges all the others back from storage.
        variant.translations.retain(|row| row.locale == medium);
        variant.translations.extend(added);
        sentence_changes.push(NextSentenceDraftChange {
            id: sentence.id,
            expected_revision: Some(sentence.revision),
            target_locale: target.into(),
            medium_locale: medium.into(),
            variant,
        });
    }
    for (offset, row) in result.proposals.examples.iter().enumerate() {
        let Some(sense) = draft
            .senses
            .iter_mut()
            .find(|s| Some(s.id) == by_index(row.sense))
        else {
            continue;
        };
        if !limit(&row.text, 5000)
            || !level(&row.level)
            || sense.sentence_ids.iter().flatten().any(|id| {
                resource
                    .iter()
                    .any(|r| r.id == *id && !r.draft.variants.is_empty())
                    || sentence_changes
                        .iter()
                        .any(|c| c.id == *id && c.expected_revision.is_none())
            })
        {
            continue;
        }
        let id = Uuid::now_v7();
        let variant: NextSentenceVariant = decode(
            json!({"id":Uuid::now_v7(),"locale":target,"level":row.level,"content":rich(&row.text)?,
            "translations":translations(result,existing.len()+offset,medium)?,"metadata":{"register_ids":[],"domain_ids":[],"sources":[{"id":Uuid::now_v7(),"source_type":"ai_composed","title":"词条助手","url":"","locator":result.run_id.to_string()}]}}),
        )?;
        sense.sentence_ids.get_or_insert_with(Vec::new).push(id);
        sentence_changes.push(NextSentenceDraftChange {
            id,
            expected_revision: None,
            target_locale: target.into(),
            medium_locale: medium.into(),
            variant,
        });
    }
    Ok(SaveNextDraft {
        expected_revision: entry.revision,
        draft,
        dialect_changes,
        sentence_changes,
    })
}
