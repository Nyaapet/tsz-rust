//! Frozen questions grounded in a reviewed form, sense and (for recognition) grammar structure.
mod catalogue;
mod selection;

use super::*;
use crate::{
    learning_tasks::repository::Tx,
    lexicon::dto::{Dialect, WordSenseV3},
    question_bank::{dto::QuestionSource, semantics::meanings_overlap},
};
use rand::seq::SliceRandom;
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MultiSelectOption {
    pub option_id: String,
    pub definition: String,
    pub source: QuestionSource,
    pub correct: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MultiSelectSnapshot {
    pub structure_id: Uuid,
    pub prompt: String,
    /// Half-open character range in the frozen prompt (Unicode scalar values).
    pub highlight_start: usize,
    pub highlight_end: usize,
    pub options: Vec<MultiSelectOption>,
}

impl MultiSelectSnapshot {
    pub fn correct_option_ids(&self) -> Vec<String> {
        self.options
            .iter()
            .filter(|o| o.correct)
            .map(|o| o.option_id.clone())
            .collect()
    }

    pub fn grade(&self, selected: &[String]) -> Result<bool, AppError> {
        let ids: HashSet<_> = selected.iter().collect();
        if selected.is_empty()
            || selected.len() > self.options.len()
            || ids.len() != selected.len()
            || !ids
                .iter()
                .all(|id| self.options.iter().any(|o| &o.option_id == *id))
        {
            return Err(AppError::bad_request(
                ErrorCode::InvalidRequestBody,
                "请选择本题中互不重复的选项",
            ));
        }
        Ok(self
            .options
            .iter()
            .all(|o| o.correct == ids.contains(&o.option_id)))
    }

    pub fn shuffle(&mut self) {
        self.options.shuffle(&mut rand::rng());
        for option in &mut self.options {
            option.option_id = Uuid::now_v7().to_string();
        }
    }

    pub(super) fn valid(&self) -> bool {
        let correct = self.options.iter().filter(|o| o.correct).count();
        (4..=6).contains(&self.options.len())
            && (2..=3).contains(&correct)
            && self.options.len() - correct >= 2
            && self.highlight_start < self.highlight_end
            && self.highlight_end <= self.prompt.chars().count()
            && self.options.iter().all(|o| chinese_prompt(&o.definition))
            && self
                .options
                .iter()
                .map(|o| &o.option_id)
                .collect::<HashSet<_>>()
                .len()
                == self.options.len()
    }
}

pub(in crate::learning_tasks) fn within_level(value: &str, limit: &str) -> bool {
    rank(value).zip(rank(limit)).is_some_and(|(v, l)| v <= l)
}

/// Prefer the shortest approved, comprehensible definition; deduplicate variants in this sense.
pub(super) fn definitions<'a>(sense: &'a WordSenseV3, level: &str) -> Vec<&'a WordDefinitionV3> {
    let mut defs: Vec<_> = sense
        .definitions
        .iter()
        .filter(|d| {
            matches!(d, WordDefinitionV3::ZhDefinition { .. })
                && within_level(definition_level(d), level)
                && definition_text(d).is_some()
        })
        .collect();
    defs.sort_by_key(|d| {
        let (id, text) = definition_text(d).expect("filtered Chinese definition");
        (text.chars().count(), id)
    });
    defs
}

#[derive(Clone)]
struct Clue {
    id: Uuid,
    text: String,
    structure: Option<Uuid>,
}

struct Material<'a> {
    entry: Uuid,
    publication: Uuid,
    content: &'a PublishedContentV3,
    pos: &'a crate::lexicon::dto::WordPosFormsV3,
    meanings: &'a crate::lexicon::dto::WordPosMeaningsV3,
    sense: &'a WordSenseV3,
    clues: Vec<Clue>,
}

impl Material<'_> {
    fn pronunciation(&self, candidate: &Candidate, dialect: Dialect) -> Option<String> {
        let readings: BTreeSet<_> = self
            .pos
            .forms
            .iter()
            .filter(|f| candidate.form_ids.contains(&f.id))
            .flat_map(|f| f.regional_variants.variants())
            .filter(|v| v.dialect == dialect || v.dialect == Dialect::Common)
            .filter(|v| candidate.answer.keys.contains(&key_v1(v.spelling)))
            .flat_map(|v| v.pronunciations.iter())
            .filter(|r| r.style == Some(crate::lexicon::dto::PronunciationStyle::Citation))
            .map(|r| r.dict_phonetic.trim())
            .filter(|ipa| !ipa.is_empty())
            .collect();
        (readings.len() == 1).then(|| readings.first().unwrap().to_string())
    }
}

pub async fn build_pool(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    ctx: &LearningContext,
    custom: &[Candidate],
    include_spelling: bool,
    include_multi_select: bool,
) -> Result<CandidatePool, AppError> {
    crate::question_bank::source::validate_context(&ctx.cefr_level, &ctx.english_variant)?;
    let mut base = build_with_policy(sources, ctx, false, true)?;
    let dialect = if ctx.english_variant == "BrE" {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    let mut materials = HashMap::new();
    for source in sources {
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
                let clues = definitions(sense, &ctx.cefr_level)
                    .into_iter()
                    .filter_map(|d| match d {
                        WordDefinitionV3::ZhDefinition {
                            id,
                            content,
                            grammar_structure_id,
                            ..
                        } => Some(Clue {
                            id: *id,
                            text: content.text().trim().to_owned(),
                            structure: *grammar_structure_id,
                        }),
                        _ => None,
                    })
                    .collect();
                materials.insert(
                    (source.entry_id, pos.pos_id, sense.id),
                    Material {
                        entry: source.entry_id,
                        publication: source.publication_id,
                        content: &source.content,
                        pos,
                        meanings,
                        sense,
                        clues,
                    },
                );
            }
        }
    }
    let mut catalog =
        catalogue::Catalogue::load(tx, &materials, custom, ctx, include_multi_select).await?;
    base.candidates.extend(custom.iter().cloned());
    use crate::learning_tasks::plans::{dto::PracticeQuestionType as Kind, readiness::TypeSupply};
    let mut eligible = Vec::new();
    let mut spellable = 0;
    let mut selectables = 0;
    for mut candidate in base.candidates {
        let unit = candidate
            .entry_id
            .zip(candidate.pos_id)
            .zip(candidate.sense_id)
            .and_then(|((entry, pos), sense)| materials.get(&(entry, pos, sense)));
        let spell = catalog
            .spelling(&candidate, unit)
            .filter(|(prompt, _)| !candidate.answer.keys.iter().any(|key| leaks(prompt, key)));
        let generated = if include_multi_select && let Some(m) = unit {
            selection::multi_select(tx, &mut catalog, m, &candidate, dialect, &ctx.cefr_level)
                .await?
        } else {
            Err("missing_structure")
        };
        if let Some((clue, definition_id)) = spell.as_ref() {
            spellable += 1;
            candidate.prompt.definition.clone_from(clue);
            candidate.definition_id = *definition_id;
            candidate.answer.form_spelling = unit.is_some();
            candidate.answer.spelling_phonetic =
                unit.and_then(|m| m.pronunciation(&candidate, dialect));
        }
        match generated {
            Ok(templates) => {
                selectables += 1;
                let mut templates = templates.into_iter();
                candidate.answer.multi_select = templates.next();
                candidate.answer.multi_select_variants = templates.collect();
            }
            Err(reason) => {
                base.choice_failures.insert(
                    candidate.unit_key.clone(),
                    if include_multi_select {
                        reason
                    } else {
                        "ambiguous_spelling"
                    }
                    .to_owned(),
                );
                if !include_spelling || spell.is_none() {
                    continue;
                }
            }
        }
        eligible.push(candidate);
    }
    if include_spelling {
        base.practice_supply
            .insert(Kind::Spelling, TypeSupply::counted(spellable));
    }
    if include_multi_select {
        base.practice_supply.insert(
            Kind::MultiSelect,
            TypeSupply::choice(selectables, &base.choice_failures),
        );
    }
    base.candidates = eligible;
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_set_ignores_order_and_rejects_duplicates_and_previous_question_ids() {
        let options = ["甲", "乙", "丙", "丁"]
            .into_iter()
            .enumerate()
            .map(|(i, definition)| MultiSelectOption {
                option_id: i.to_string(),
                definition: definition.into(),
                correct: i < 2,
                source: QuestionSource {
                    entry_id: Uuid::nil(),
                    publication_id: Uuid::nil(),
                    pos_id: Uuid::nil(),
                    sense_id: Uuid::nil(),
                    definition_id: Uuid::now_v7(),
                    form_id: Uuid::nil(),
                },
            })
            .collect();
        let mut snapshot = MultiSelectSnapshot {
            structure_id: Uuid::nil(),
            prompt: "draw".into(),
            highlight_start: 0,
            highlight_end: 4,
            options,
        };
        assert!(snapshot.grade(&["1".into(), "0".into()]).unwrap());
        assert!(!snapshot.grade(&["1".into()]).unwrap());
        assert!(
            !snapshot
                .grade(&["0".into(), "1".into(), "2".into()])
                .unwrap()
        );
        assert!(snapshot.grade(&["0".into(), "0".into()]).is_err());
        let old = snapshot.correct_option_ids();
        snapshot.shuffle();
        assert!(snapshot.grade(&old).is_err());
        assert!(snapshot.grade(&snapshot.correct_option_ids()).unwrap());
    }
}
