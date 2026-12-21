use super::{TranslationClue, TranslationExample, review::sentence_key};
use crate::{
    error::AppError,
    learning_tasks::{dto::*, question::*, repository::*},
    lexicon::{
        dto::{AssociationTargetSource, Dialect, WordDefinitionV3},
        published::allowed_form_senses,
        text_tokenization::tokenize,
    },
    lexicon_next::{
        publication_model::NextPublicationSnapshot,
        sentence_model::{
            NextSentenceTarget, NextSentenceTranslationStyle as Style, NextSentenceVariant,
        },
    },
    platform::text::key_v1,
    wordlists::dto::WordlistMeaningSelection,
};
use sqlx::types::Json;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

// The assessment document is deliberately small. Resolve sentences from the
// *same* allowed native publication, never from an independently edited draft.
pub(in crate::learning_tasks) async fn candidates(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
) -> Result<Vec<Candidate>, AppError> {
    project(tx, access, context, None).await
}

type Selections = HashMap<(Uuid, Uuid), Json<WordlistMeaningSelection>>;

pub(in crate::learning_tasks) async fn skill_candidates(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    selections: &Selections,
) -> Result<Vec<Candidate>, AppError> {
    let mut slots = Vec::new();
    for candidate in project(tx, access, context, Some(selections)).await? {
        // The scheduler also applies its per-entry cap across senses and skills.
        // Extra examples remain in the frozen pool for reviews and corrections.
        for i in 0..=candidate.answer.translation_variants.len().min(2) {
            let mut slot = candidate.clone();
            if i > 0 {
                rotate_remedy(&mut slot.answer, i - 1);
            }
            let example = slot.answer.translation.as_ref().ok_or_else(unavailable)?;
            slot.prompt = prompt(example);
            slot.unit_key
                .push_str(&format!(":example:{}", example.sentence_id));
            slots.push(slot);
        }
    }
    Ok(slots)
}

pub(crate) async fn project(
    tx: &mut Tx<'_>,
    access: &SourceAccess,
    context: &LearningContext,
    selections: Option<&Selections>,
) -> Result<Vec<Candidate>, AppError> {
    let skill = selections.is_some();
    let sources = access.learning_sources(&context.english_variant)?;
    let ids: Vec<_> = sources
        .iter()
        .map(|s| s.publication_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let publications: HashMap<_, _> = sqlx::query_as::<_, (Uuid, Json<NextPublicationSnapshot>)>(
        "SELECT id,snapshot FROM lexicon_next.publications WHERE id=ANY($1)
         AND jsonb_array_length(snapshot->'sentence_resources') > 0",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .into_iter()
    .collect();
    let locale = if context.english_variant == "BrE" {
        "en-GB"
    } else {
        "en-US"
    };
    let mut seen = HashSet::new();
    let mut sentences = HashSet::new();
    let mut references = HashSet::new();
    let mut skill_prompts = HashSet::new();
    let mut result = Vec::new();
    for source in sources {
        let Some(published) = publications.get(&source.publication_id) else {
            continue;
        };
        let by_id: HashMap<_, _> = published
            .sentence_resources
            .iter()
            .map(|s| (s.id, s))
            .collect();
        let sense_ids: HashMap<_, _> = published
            .draft
            .senses
            .iter()
            .map(|s| (s.id, s.sentence_ids.as_deref().unwrap_or_default()))
            .collect();
        for pos in &source.content.forms.pos {
            let Some(meanings) = source
                .content
                .meanings
                .pos
                .iter()
                .find(|p| p.pos_id == pos.pos_id)
            else {
                continue;
            };
            for sense in &meanings.senses {
                let Some(ids) = sense_ids.get(&sense.id) else {
                    continue;
                };
                if ids.is_empty()
                    || ((skill || context.cefr_level == "Pre-A1")
                        && !structured::within_level(&sense.level, &context.cefr_level))
                {
                    continue;
                }
                let selection =
                    selections.and_then(|map| map.get(&(source.wordlist_id, source.entry_id)));
                let owner = TargetOwner {
                    entry_id: source.entry_id,
                    pos_id: pos.pos_id,
                    sense_id: sense.id,
                };
                let mut forms = Vec::new();
                for form in &pos.forms {
                    if source.content.excluded_form_ids.contains(&form.id)
                        || !allowed_form_senses(pos, &source.content.meanings, form.id)
                            .any(|s| s.id == sense.id)
                    {
                        continue;
                    }
                    for variant in form.regional_variants.variants() {
                        if english_spelling(variant.spelling) {
                            forms.push((
                                form.id,
                                variant.dialect,
                                form.form_type.as_str() == "base",
                                variant.spelling.to_owned(),
                            ));
                        }
                    }
                }
                let common = |dialect| {
                    dialect == Dialect::Common
                        || matches!(
                            (locale, dialect),
                            ("en-GB", Dialect::Uk) | ("en-US", Dialect::Us)
                        )
                };
                let Some((_, _, _, target_word)) = forms
                    .iter()
                    .find(|(_, d, base, _)| common(*d) && *base)
                    .or_else(|| forms.iter().find(|(_, d, _, _)| common(*d)))
                else {
                    continue;
                };
                let Some((definition_id, gloss)) = sense.definitions.iter().find_map(|d| match d {
                    WordDefinitionV3::ZhDefinition {
                        id, content, level, ..
                    }
                    | WordDefinitionV3::ZhSentence {
                        id, content, level, ..
                    } if chinese_prompt(content.text())
                        && ((!skill && context.cefr_level != "Pre-A1")
                            || structured::within_level(level, &context.cefr_level))
                        && selection.is_none_or(|s| {
                            s.publication_id == source.publication_id
                                && s.definition_ids.contains(id)
                        }) =>
                    {
                        Some((*id, content.text().trim()))
                    }
                    _ => None,
                }) else {
                    continue;
                };
                let mut examples = Vec::new();
                let mut prompts = HashSet::new();
                for id in *ids {
                    let Some(sentence) = by_id.get(id) else {
                        continue;
                    };
                    let single_owner =
                        sense_ids.values().filter(|ids| ids.contains(id)).count() == 1;
                    let variants = &sentence.draft.variants;
                    let verification = |v: &NextSentenceVariant| {
                        (structured::within_level(&v.level, &context.cefr_level)
                            && (1..=500).contains(&v.content.text().trim().chars().count())
                            && english_spelling(v.content.text().trim()))
                        .then(|| owner.verification(v, &forms, single_owner))
                        .flatten()
                    };
                    let Some((primary, clues, verified)) = [locale, "en"]
                        .into_iter()
                        .filter_map(|l| variants.iter().find(|v| v.locale == l))
                        .find_map(|v| {
                            let verified = verification(v)?;
                            let clues = chinese_clues(v, &forms, &context.cefr_level);
                            (!clues.is_empty()).then_some((v, clues, verified))
                        })
                    else {
                        continue;
                    };
                    let clue = &clues[0];
                    let reference = primary.content.text().trim().to_owned();
                    if skill {
                        let sentence_key = (source.entry_id, *id);
                        let english = (source.entry_id, super::review::sentence_key(&reference));
                        let chinese = (source.entry_id, key_v1(&clue.text));
                        if sentences.contains(&sentence_key)
                            || references.contains(&english)
                            || skill_prompts.contains(&chinese)
                        {
                            continue;
                        }
                        sentences.insert(sentence_key);
                        references.insert(english);
                        skill_prompts.insert(chinese);
                    } else if !prompts.insert(clue.text.clone()) {
                        continue;
                    }
                    let mut verified_answers = Vec::new();
                    if verified {
                        verified_answers.push(reference.clone());
                    }
                    let exact_alternatives = variants
                        .iter()
                        .filter(|v| {
                            v.id != primary.id
                                && matches!(v.locale.as_str(), "en" | "en-GB" | "en-US")
                        })
                        .filter_map(|v| {
                            let verified = verification(v)?;
                            if chinese_clue(v, &forms, &context.cefr_level)?.text != clue.text {
                                return None;
                            }
                            let answer = v.content.text().trim().to_owned();
                            if verified {
                                verified_answers.push(answer.clone());
                            }
                            Some(answer)
                        })
                        .collect();
                    let mut target_forms: Vec<_> =
                        forms.iter().map(|(_, _, _, s)| s.clone()).collect();
                    target_forms.sort();
                    target_forms.dedup();
                    examples.push(TranslationExample {
                        sentence_id: *id,
                        clues: if skill { clues } else { vec![clues[0].clone()] },
                        reference,
                        exact_alternatives,
                        verified_answers,
                        target_word: target_word.clone(),
                        target_forms,
                        part_of_speech: pos.pos.clone(),
                        sense_definition: gloss.chars().take(400).collect(),
                    });
                    if !skill && examples.len() == 4 {
                        break;
                    }
                }
                let mut examples = examples.into_iter();
                let Some(example) = examples.next() else {
                    continue;
                };
                let unit_key = format!("{}:{}:{}", source.entry_id, pos.pos_id, sense.id);
                if !seen.insert(unit_key.clone()) {
                    continue;
                }
                let mut form_ids: Vec<_> = forms.iter().map(|(id, _, _, _)| *id).collect();
                form_ids.sort_unstable();
                form_ids.dedup();
                let prompt = prompt(&example);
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
                    form_ids,
                    unit_key,
                    prompt,
                    answer: AnswerSnapshot {
                        translation: Some(example),
                        custom_options: vec![],
                        custom_variants: None,
                        post_answer_form: false,
                        full_structure: None,
                        dictation: None,
                        translation_variants: examples.collect(),
                        follow_along: None,
                        custom_word: None,
                        wordlist_fallback: false,
                        choice: None,
                        multi_select: None,
                        multi_select_variants: vec![],
                        form_spelling: false,
                        spelling_phonetic: None,
                        answers: vec![],
                        keys: vec![],
                        normalization_version: ANSWER_NORMALIZATION_VERSION,
                    },
                });
            }
        }
    }
    Ok(result)
}

struct TargetOwner {
    entry_id: Uuid,
    pos_id: Uuid,
    sense_id: Uuid,
}

impl TargetOwner {
    // None excludes the variant. Only an explicit association can confirm target use.
    fn verification(
        &self,
        variant: &NextSentenceVariant,
        forms: &[(Uuid, Dialect, bool, String)],
        single_owner: bool,
    ) -> Option<bool> {
        let mut annotated = false;
        for annotation in variant.associations.iter().flatten() {
            if let NextSentenceTarget::Linked {
                target_source,
                target_entry_id,
                target_pos_id,
                target_form_id,
                target_sense_id,
                ..
            } = &annotation.target
                && *target_entry_id == self.entry_id
                && *target_source != Some(AssociationTargetSource::V3)
            {
                if *target_pos_id != self.pos_id || *target_sense_id != self.sense_id {
                    return None;
                }
                // An explicit link to a disabled form must not fall back to a
                // different, enabled form with the same surface (e.g. cut).
                if !forms.iter().any(|(id, _, _, _)| id == target_form_id) {
                    return None;
                }
                annotated = true;
            }
        }
        if annotated {
            return Some(true);
        }
        (single_owner && unique_occurrence(variant.content.text(), forms).is_some())
            .then_some(false)
    }
}

pub(in crate::learning_tasks) fn choice_example(
    published: &NextPublicationSnapshot,
    target: &crate::question_bank::dto::QuestionCandidate,
    context: &LearningContext,
) -> Option<LearningChoiceExample> {
    let source = &target.source;
    let senses = &published.draft.senses;
    let ids = senses
        .iter()
        .find(|s| s.id == source.sense_id)?
        .sentence_ids
        .as_ref()?;
    let locale = if context.english_variant == "BrE" {
        "en-GB"
    } else {
        "en-US"
    };
    let forms = [(
        source.form_id,
        Dialect::Common,
        true,
        target.spelling.clone(),
    )];
    let sentences: HashMap<_, _> = published
        .sentence_resources
        .iter()
        .map(|s| (s.id, s))
        .collect();
    ids.iter().find_map(|id| {
        let variants = &sentences.get(id)?.draft.variants;
        let single_owner = senses
            .iter()
            .filter(|s| s.sentence_ids.as_ref().is_some_and(|ids| ids.contains(id)))
            .count()
            == 1;
        [locale, "en"].into_iter().find_map(|lang| {
            let variant = variants.iter().find(|v| v.locale == lang)?;
            let text = variant.content.text();
            if !structured::within_level(&variant.level, &context.cefr_level)
                || text.chars().count() > 500
                || !english_spelling(text)
            {
                return None;
            }
            // Explicit links can identify an inflection or disambiguate repeated spellings.
            let mut linked = variant.associations.iter().flatten().filter(|a| {
                matches!(&a.target, NextSentenceTarget::Linked {
                    target_source, target_entry_id, target_pos_id, target_sense_id, ..
                } if *target_source != Some(AssociationTargetSource::V3)
                    && *target_entry_id == source.entry_id
                    && *target_pos_id == source.pos_id
                    && *target_sense_id == source.sense_id)
            });
            let span = if let Some(link) = linked.next() {
                let NextSentenceTarget::Linked {
                    target_base_form_id,
                    target_form_id,
                    ..
                } = &link.target
                else {
                    return None;
                };
                let [segment] = link.source_segments.as_slice() else {
                    return None;
                };
                if linked.next().is_some()
                    || (*target_form_id != source.form_id && *target_base_form_id != source.form_id)
                    || segment.start >= segment.end
                    || segment.end > text.chars().count()
                    || !text
                        .chars()
                        .skip(segment.start)
                        .take(segment.end - segment.start)
                        .eq(segment.surface.chars())
                {
                    return None;
                }
                segment.start..segment.end
            } else {
                if !single_owner {
                    return None;
                }
                let span = unique_occurrence(text, &forms)?;
                if variant
                    .associations
                    .iter()
                    .flatten()
                    .flat_map(|a| &a.source_segments)
                    .any(|s| s.start < span.end && span.start < s.end)
                {
                    return None;
                }
                span
            };
            Some(LearningChoiceExample {
                text: text.to_owned(),
                translation: chinese_clue(variant, &forms, &context.cefr_level)?.text,
                highlight_start: span.start,
                highlight_end: span.end,
            })
        })
    })
}

#[test]
fn choice_example_uses_the_linked_sense_and_surface_before_spelling() {
    use serde_json::json;
    let id = Uuid::now_v7();
    let target = serde_json::from_value(json!({
        "candidate_ref":"bat", "content_fingerprint":"bat", "spelling":"bat",
        "part_of_speech":"noun","level":"A1","definition":"蝙蝠","other_definitions":[],
        "accepted_spellings":["bat"],"answer_profile":"BrE","form_type":"base","teaching_eligible":true,
        "source":{"entry_id":id,"publication_id":id,"pos_id":id,"sense_id":id,"definition_id":id,"form_id":id}
    })).unwrap();
    let mut raw = json!({
        "draft":{"schema_version":1,"headword":"bat","forms":[],"senses":[{
            "id":id,"part_of_speech":"noun","definitions":[],"equivalents":[],"sentence_ids":[id]
        }]},"relation_targets":[],"sentence_resources":[{
            "id":id,"target_language":"en","owner_id":id,"revision":1,"updated_at":chrono::Utc::now(),"reference_count":1,
            "draft":{"schema_version":1,"variants":[{
                "id":id,"locale":"en","level":"A1","content":{"version":2,"text":"He swung the bat.","annotations":[]},
                "translations":[{"id":id,"locale":"zh-Hans","style":"balanced_fluency","content":{"version":2,"text":"他挥动了球棒。","annotations":[]}}],
                "associations":[{"id":id,"source_dialect":"common","source_segments":[{"start":13,"end":16,"surface":"bat"}],
                    "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":Uuid::now_v7(),
                    "target_pos_id":id,"target_form_id":id,"target_base_form_id":id,"target_variant_id":id,"target_sense_id":id}}]
            }]}
        }]
    });
    let ctx = LearningContext {
        cefr_level: "A1".into(),
        english_variant: "BrE".into(),
    };
    let example = |row| choice_example(&serde_json::from_value(row).unwrap(), &target, &ctx);
    assert!(example(raw.clone()).is_none());
    for (sentence, surface) in [("A bat met a bat.", "bat"), ("A bat met 2 bats.", "bats")] {
        let v = &mut raw["sentence_resources"][0]["draft"]["variants"][0];
        v["content"]["text"] = json!(sentence);
        let link = &mut v["associations"][0];
        link["target"]["target_entry_id"] = json!(id);
        link["target"]["target_form_id"] =
            json!(if surface == "bat" { id } else { Uuid::now_v7() });
        link["source_segments"] = json!([{"start":12,"end":12+surface.len(),"surface":surface}]);
        let found = example(raw.clone()).expect("explicitly linked occurrence");
        assert_eq!(
            found.highlight_start..found.highlight_end,
            12..12 + surface.len()
        );
    }
}

fn unique_occurrence(
    text: &str,
    forms: &[(Uuid, Dialect, bool, String)],
) -> Option<std::ops::Range<usize>> {
    let chars: Vec<_> = text.chars().collect();
    let tokens = tokenize(text);
    let mut found: Option<std::ops::Range<usize>> = None;
    for (_, _, _, form) in forms {
        let width = tokenize(form).len();
        if width == 0 || width > tokens.len() {
            continue;
        }
        let key = key_v1(form);
        for window in tokens.windows(width) {
            let start = window[0].range.start;
            let end = window[width - 1].range.end;
            let word: String = chars[start..end].iter().collect();
            if key_v1(&word) == key {
                if found.as_ref().is_some_and(|range| range.start != start) {
                    return None;
                }
                found = Some(start..end);
            }
        }
    }
    found
}

pub(in crate::learning_tasks) fn chinese_clue(
    variant: &NextSentenceVariant,
    forms: &[(Uuid, Dialect, bool, String)],
    level: &str,
) -> Option<TranslationClue> {
    chinese_clues(variant, forms, level).into_iter().next()
}

fn chinese_clues(
    variant: &NextSentenceVariant,
    forms: &[(Uuid, Dialect, bool, String)],
    level: &str,
) -> Vec<TranslationClue> {
    // Select once when freezing the exercise. Review uses this same clue.
    let preferred = match level {
        "Pre-A1" | "A1" | "A2" => Style::WordForWord,
        "C1" | "C2" => Style::AdaptedCreation,
        _ => Style::BalancedFluency,
    };
    let mut translations: Vec<_> = variant
        .translations
        .iter()
        .filter(|t| {
            let text = t.content.text().trim();
            matches!(t.locale.as_str(), "zh-Hans" | "zh-Hant")
                && chinese_prompt(text)
                && text.chars().count() <= 500
                && !forms
                    .iter()
                    .any(|(_, _, _, word)| leaks(text, &key_v1(word)))
        })
        .collect();
    translations.sort_by_key(|t| {
        let style = match t.style {
            Style::BalancedFluency => 0,
            Style::WordForWord => 1,
            Style::AdaptedCreation => 2,
        };
        (t.locale != "zh-Hans", t.style != preferred, style)
    });
    let mut seen = HashSet::new();
    translations
        .into_iter()
        .filter(|t| seen.insert(t.content.text().trim()))
        .map(|t| TranslationClue {
            text: t.content.text().trim().to_owned(),
            style: t.style.clone(),
        })
        .collect()
}

pub(in crate::learning_tasks) fn prompt(example: &TranslationExample) -> LearningPrompt {
    LearningPrompt {
        definition: example.clues[0].text.clone(),
        part_of_speech: example.part_of_speech.clone(),
    }
}

pub(crate) fn rotate_remedy(snapshot: &mut AnswerSnapshot, prior: usize) {
    let n = snapshot.translation_variants.len();
    if let Some(current) = snapshot.translation.as_mut()
        && n > 0
    {
        std::mem::swap(current, &mut snapshot.translation_variants[prior % n]);
    }
}

// Select only while materializing a new run. Recovery always reads the exact
// saved sentence, including the original Chinese prompt used by the reviewer.
pub(in crate::learning_tasks) async fn rotate_skill_examples(
    tx: &mut Tx<'_>,
    run: Uuid,
) -> Result<(), AppError> {
    #[derive(sqlx::FromRow)]
    struct Slot {
        id: Uuid,
        entry_id: Uuid,
        answer_snapshot: Json<AnswerSnapshot>,
        history: Vec<Uuid>,
    }
    let mut rows = sqlx::query_as::<_, Slot>(
        "SELECT q.id,q.entry_id,q.answer_snapshot,ARRAY(
             SELECT (p.answer_snapshot#>>'{translation,sentence_id}')::uuid
             FROM learning_questions p JOIN learning_answers a ON a.question_id=p.id
             WHERE p.cycle_id=q.cycle_id AND p.entry_id=q.entry_id AND p.run_id<>q.run_id
                AND p.answer_snapshot ? 'translation'
             GROUP BY 1 ORDER BY max(a.accepted_at) DESC,1
         ) AS history
         FROM learning_questions q
         WHERE q.run_id=$1 AND q.answer_snapshot ? 'translation' ORDER BY q.position",
    )
    .bind(run)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut used = HashSet::new();
    for slot in &mut rows {
        let snapshot = &mut slot.answer_snapshot.0;
        let current = snapshot.translation.as_ref().ok_or_else(unavailable)?;
        let index = std::iter::once(current)
            .chain(&snapshot.translation_variants)
            .enumerate()
            .filter(|(_, v)| !used.contains(&(slot.entry_id, v.sentence_id)))
            .min_by_key(|(_, v)| {
                std::cmp::Reverse(
                    slot.history
                        .iter()
                        .position(|id| *id == v.sentence_id)
                        .unwrap_or(usize::MAX),
                )
            })
            .map(|(index, _)| index)
            .ok_or_else(unavailable)?;
        if index != 0 {
            rotate_remedy(snapshot, index - 1);
        }
        used.insert((
            slot.entry_id,
            snapshot
                .translation
                .as_ref()
                .ok_or_else(unavailable)?
                .sentence_id,
        ));
    }
    for mut slot in rows {
        // Prefer a different, unseen sentence from the same sense for a remedy.
        slot.answer_snapshot.translation_variants.sort_by_key(|v| {
            (
                used.contains(&(slot.entry_id, v.sentence_id)),
                slot.history.contains(&v.sentence_id),
            )
        });
        let example = slot
            .answer_snapshot
            .translation
            .as_ref()
            .ok_or_else(unavailable)?;
        sqlx::query(
            "UPDATE learning_questions SET prompt_snapshot=$2,answer_snapshot=$3 WHERE id=$1",
        )
        .bind(slot.id)
        .bind(Json(prompt(example)))
        .bind(slot.answer_snapshot)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    Ok(())
}

pub(in crate::learning_tasks) async fn rotate_review_examples(
    tx: &mut Tx<'_>,
    run: Uuid,
) -> Result<(), AppError> {
    let rows = sqlx::query_as::<_, (Uuid, Json<AnswerSnapshot>, Option<Uuid>)>(
        "SELECT q.id,q.answer_snapshot,previous.sentence_id
         FROM learning_questions q
         LEFT JOIN LATERAL (
             SELECT (p.answer_snapshot#>>'{translation,sentence_id}')::uuid AS sentence_id
             FROM learning_questions p JOIN learning_answers a ON a.question_id=p.id
             WHERE p.cycle_unit_id=q.cycle_unit_id AND p.run_id<>q.run_id
               AND p.answer_snapshot ? 'translation'
             ORDER BY a.accepted_at DESC,a.id DESC LIMIT 1
         ) previous ON true
         WHERE q.run_id=$1 AND q.practice_kind='review' AND q.answer_snapshot ? 'translation'",
    )
    .bind(run)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    for (id, Json(mut snap), previous) in rows {
        let Some(current) = snap.translation.as_ref() else {
            continue;
        };
        if previous == Some(current.sentence_id)
            && let Some(next) = snap
                .translation_variants
                .iter()
                .find(|x| {
                    x.sentence_id != current.sentence_id
                        && sentence_key(&x.reference) != sentence_key(&current.reference)
                })
                .cloned()
        {
            let prompt = prompt(&next);
            snap.translation = Some(next);
            sqlx::query(
                "UPDATE learning_questions SET answer_snapshot=$2,prompt_snapshot=$3 WHERE id=$1",
            )
            .bind(id)
            .bind(Json(snap))
            .bind(Json(prompt))
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        }
    }
    Ok(())
}

#[test]
fn learner_level_selects_one_safe_clue() {
    use serde_json::json;
    let id = Uuid::now_v7();
    let forms = [(id, Dialect::Common, true, "centre".to_owned())];
    let mut v:NextSentenceVariant=serde_json::from_value(json!({"id":id,"locale":"en","level":"A1","content":{"version":2,"text":"Centre the logo.","annotations":[]},"translations":[
        {"id":id,"locale":"zh-Hans","style":"balanced_fluency","content":{"version":2,"text":"把标志放在中央。","annotations":[]}},
        {"id":Uuid::now_v7(),"locale":"zh-Hans","style":"word_for_word","content":{"version":2,"text":"居中标志。","annotations":[]}},
        {"id":Uuid::now_v7(),"locale":"zh-Hans","style":"adapted_creation","content":{"version":2,"text":"让标志居中。","annotations":[]}}
    ]})).unwrap();
    for (level, index) in [
        ("A1", 1),
        ("A2", 1),
        ("B1", 0),
        ("B2", 0),
        ("C1", 2),
        ("C2", 2),
    ] {
        assert_eq!(
            chinese_clue(&v, &forms, level).unwrap().style,
            v.translations[index].style
        );
    }
    v.translations[1].content =
        serde_json::from_value(json!({"version":2,"text":"请用 centre。","annotations":[]}))
            .unwrap();
    assert_eq!(
        chinese_clue(&v, &forms, "A1").unwrap().style,
        Style::BalancedFluency
    );
}

#[test]
fn linked_but_disabled_form_cannot_fall_back_to_a_homograph() {
    use serde_json::json;
    let id = Uuid::now_v7();
    let owner = TargetOwner {
        entry_id: id,
        pos_id: id,
        sense_id: id,
    };
    let forms = vec![(id, Dialect::Common, true, "cut".to_owned())];
    let sentence:NextSentenceVariant=serde_json::from_value(json!({
        "id":id,"locale":"en","level":"A1",
        "content":{"version":2,"text":"I cut it yesterday.","annotations":[]},
        "translations":[],
        "associations":[{"id":id,"source_dialect":"common","source_segments":[{"start":2,"end":5,"surface":"cut"}],
        "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":id,
            "target_pos_id":id,"target_form_id":Uuid::now_v7(),"target_base_form_id":id,"target_variant_id":id,"target_sense_id":id}}]
    })).unwrap();
    assert_eq!(owner.verification(&sentence, &forms, true), None);
}
