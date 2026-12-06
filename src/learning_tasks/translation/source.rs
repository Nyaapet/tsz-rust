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
                if ids.is_empty() {
                    continue;
                }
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
                    WordDefinitionV3::ZhDefinition { id, content, .. }
                    | WordDefinitionV3::ZhSentence { id, content, .. }
                        if chinese_prompt(content.text()) =>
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
                    let valid = |v: &NextSentenceVariant| {
                        structured::within_level(&v.level, &context.cefr_level)
                            && (1..=500).contains(&v.content.text().trim().chars().count())
                            && english_spelling(v.content.text().trim())
                            && owner.matches(v, &forms, single_owner)
                    };
                    let Some((primary, clues)) = [locale, "en"]
                        .into_iter()
                        .filter_map(|l| variants.iter().find(|v| v.locale == l))
                        .filter(|v| valid(v))
                        .find_map(|v| {
                            let clues = chinese_clues(v, &forms);
                            (!clues.is_empty()).then_some((v, clues))
                        })
                    else {
                        continue;
                    };
                    if !prompts.insert(clues[0].text.clone()) {
                        continue;
                    }
                    let reference = primary.content.text().trim().to_owned();
                    let exact_alternatives = variants
                        .iter()
                        .filter(|v| {
                            v.id != primary.id
                                && matches!(v.locale.as_str(), "en" | "en-GB" | "en-US")
                                && valid(v)
                                && chinese_clues(v, &forms)
                                    .first()
                                    .is_some_and(|c| c.text == clues[0].text)
                        })
                        .map(|v| v.content.text().trim().to_owned())
                        .collect();
                    let mut target_forms: Vec<_> =
                        forms.iter().map(|(_, _, _, s)| s.clone()).collect();
                    target_forms.sort();
                    target_forms.dedup();
                    examples.push(TranslationExample {
                        sentence_id: *id,
                        clues,
                        reference,
                        exact_alternatives,
                        target_word: target_word.clone(),
                        target_forms,
                        part_of_speech: pos.pos.clone(),
                        sense_definition: gloss.chars().take(400).collect(),
                    });
                    if examples.len() == 4 {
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
    fn matches(
        &self,
        variant: &NextSentenceVariant,
        forms: &[(Uuid, Dialect, bool, String)],
        single_owner: bool,
    ) -> bool {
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
                    return false;
                }
                annotated |= forms.iter().any(|(id, _, _, _)| id == target_form_id);
            }
        }
        if annotated {
            return true;
        }
        // For older sentences there may be no annotation. A uniquely owned sense
        // and a unique full-token occurrence of an allowed form anchor the example.
        single_owner && unique_occurrence(variant.content.text(), forms)
    }
}

fn unique_occurrence(text: &str, forms: &[(Uuid, Dialect, bool, String)]) -> bool {
    let chars: Vec<_> = text.chars().collect();
    let tokens = tokenize(text);
    let mut starts = HashSet::new();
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
                starts.insert(start);
            }
        }
    }
    starts.len() == 1
}

fn chinese_clues(
    variant: &NextSentenceVariant,
    forms: &[(Uuid, Dialect, bool, String)],
) -> Vec<TranslationClue> {
    let items: Vec<_> = variant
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
    let medium = if items.iter().any(|t| t.locale == "zh-Hans") {
        "zh-Hans"
    } else {
        "zh-Hant"
    };
    let mut clues = Vec::<TranslationClue>::new();
    let mut seen = HashSet::new();
    for style in [
        Style::BalancedFluency,
        Style::WordForWord,
        Style::AdaptedCreation,
    ] {
        if let Some(t) = items
            .iter()
            .find(|t| t.locale == medium && t.style == style)
        {
            let text = t.content.text().trim();
            let same_facts = clues.first().is_none_or(|primary| {
                let negatives =
                    |s: &str| s.contains(['不', '没', '沒', '无', '無', '未', '别', '別', '勿']);
                negatives(&primary.text) == negatives(text)
                    && primary
                        .text
                        .chars()
                        .filter(char::is_ascii_digit)
                        .eq(text.chars().filter(char::is_ascii_digit))
            });
            let key = text
                .trim_end_matches(['。', '.'])
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>();
            if same_facts && seen.insert(key) {
                clues.push(TranslationClue {
                    text: text.to_owned(),
                    style,
                });
            }
        }
    }
    clues
}

fn prompt(example: &TranslationExample) -> LearningPrompt {
    LearningPrompt {
        definition: example.clues[0].text.clone(),
        part_of_speech: example.part_of_speech.clone(),
    }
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
