//! Frozen questions grounded in a reviewed form, sense and (for recognition) grammar structure.
mod catalogue;
mod contrast;
mod review;
mod review_evidence;
mod selection;
pub(crate) use review::WordlistQueue;
pub(crate) use selection::curated;
pub(crate) use selection::english_glosses;
pub(in crate::learning_tasks) use selection::{locate_usage, neutral_context};

pub(crate) use review::run_worker as run_multiselect_review_worker;
pub(crate) use review::schedule as schedule_multiselect_preparation;
pub use review::{
    prepare_once as prepare_published_multiselect_once, run_once as run_multiselect_review_once,
};

use super::*;
use crate::{
    learning_tasks::repository::Tx,
    lexicon::dto::{Dialect, WordSenseV3},
    question_bank::{dto::QuestionSource, semantics::meanings_overlap},
};
use rand::seq::SliceRandom;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MultiSelectOption {
    pub option_id: String,
    pub definition: String,
    pub source: QuestionSource,
    pub correct: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MultiSelectSnapshot {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) list_scoped: bool,
    pub structure_id: Uuid,
    pub prompt: String,
    /// Half-open character range in the frozen prompt (Unicode scalar values).
    pub highlight_start: usize,
    pub highlight_end: usize,
    pub options: Vec<MultiSelectOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) evidence: Option<MultiSelectEvidence>,
}

/// Internal proof references for the frozen publication options. Option IDs are
/// shuffled at materialization, so evidence is keyed by published definition ID.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct MultiSelectEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed: Option<curated::Stamp>,
    catalog_revision: Vec<u8>,
    formal_revision: Option<String>,
    target_readings: BTreeSet<String>,
    options: BTreeMap<Uuid, OptionEvidence>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct OptionEvidence {
    dictionary_sense: crate::question_bank::semantics::DictionarySenseId,
    synset: Option<String>,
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

fn visible_correct_options(
    positive: &[crate::question_bank::dto::QuestionCandidate],
) -> &[crate::question_bank::dto::QuestionCandidate] {
    &positive[..positive.len().min(3)]
}

pub(in crate::learning_tasks) fn within_level(value: &str, limit: &str) -> bool {
    crate::cefr::within_level(value, limit)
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
        (definition_level(d) == "Pre-A1", text.chars().count(), id)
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
    archive_generation: i64,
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

fn load_materials<'a>(
    sources: &'a [LearningSource],
    ctx: &LearningContext,
) -> HashMap<(Uuid, Uuid, Uuid), Material<'a>> {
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
                        archive_generation: source.archive_generation,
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
    materials
}

/// A disposable result for criterion-preserving contextual-choice replays.
pub struct ContextualSingleReplayRow {
    pub prompt: String,
    pub reason: Option<&'static str>,
    pub choice: Option<crate::question_bank::learning::ChoiceSnapshot>,
    pub target_synset: Option<String>,
    pub candidates: Vec<ContextualSingleCandidateAudit>,
}

#[derive(Serialize)]
pub struct ContextualSingleCandidateAudit {
    pub spelling: String,
    pub definition: String,
    pub synset: Option<String>,
    pub outcome: &'static str,
}

impl ContextualSingleReplayRow {
    pub fn grade_round_trip(&self) -> Result<Option<Vec<bool>>, AppError> {
        use crate::question_bank::learning::{grade, shuffle_answer};
        let Some(choice) = self.choice.clone() else {
            return Ok(None);
        };
        let mut snapshot = AnswerSnapshot {
            translation: None,
            custom_options: vec![],
            custom_variants: None,
            post_answer_form: false,
            full_structure: None,
            dictation: None,
            translation_variants: Vec::new(),
            follow_along: None,
            custom_word: None,
            wordlist_fallback: false,
            choice: Some(choice),
            multi_select: None,
            multi_select_variants: Vec::new(),
            form_spelling: false,
            spelling_phonetic: None,
            answers: Vec::new(),
            keys: Vec::new(),
            normalization_version: ANSWER_NORMALIZATION_VERSION,
        };
        shuffle_answer(&mut snapshot, None);
        let encoded = serde_json::to_vec(&snapshot).map_err(AppError::internal)?;
        let reread: AnswerSnapshot =
            serde_json::from_slice(&encoded).map_err(AppError::internal)?;
        let frozen = reread
            .choice
            .as_ref()
            .expect("the local snapshot includes the choice");
        let mut options = frozen
            .options
            .iter()
            .map(|option| grade(&reread, &option.option_id).map(|(_, right)| right))
            .collect::<Result<Vec<_>, _>>()?;
        options.sort_unstable();
        Ok(Some(options))
    }
}

/// The replay uses normal source access and the same distractor engine as structured practice.
/// It does not create a task or run and only evaluates the requested current structures.
pub async fn replay_contextual_single(
    tx: &mut Tx<'_>,
    auth: &crate::auth::extract::AuthUser,
    wordlists: &[Uuid],
    structures: &[(Uuid, Uuid)],
) -> Result<Vec<ContextualSingleReplayRow>, AppError> {
    use crate::learning_tasks::repository;
    if structures.len() > 30 || {
        let mut seen = HashSet::new();
        structures.iter().any(|pair| !seen.insert(*pair))
    } {
        return Err(repository::invalid("请选择不超过 30 个不同的例句结构"));
    }
    let ctx = repository::learner(tx, auth).await?;
    let access = repository::sources(tx, auth, wordlists).await?;
    if access.lists.len() != wordlists.len() {
        return Err(repository::unavailable());
    }
    let sources = access.learning_sources(&ctx.english_variant)?;
    let materials = load_materials(&sources, &ctx);
    let dialect = if ctx.english_variant == "BrE" {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    let mut catalog = catalogue::Catalogue::load(tx, &materials, &[], &ctx, true).await?;
    let mut rows = Vec::new();
    for (entry, structure) in structures {
        let matching: Vec<_> = materials
            .values()
            .filter(|m| {
                m.entry == *entry && m.clues.iter().any(|cl| cl.structure == Some(*structure))
            })
            .collect();
        if let [material] = matching.as_slice() {
            rows.push(
                selection::contextual_single(tx, &mut catalog, material, *structure, dialect, &ctx)
                    .await?,
            );
        } else {
            rows.push(ContextualSingleReplayRow {
                prompt: String::new(),
                reason: Some("expected_one_correct_meaning"),
                choice: None,
                target_synset: None,
                candidates: Vec::new(),
            });
        }
    }
    if review::evidence_revision(tx, catalog.contrast.revision()).await?
        != catalog.evidence_revision
    {
        return Err(repository::conflict("词典来源已变化，请重新预览"));
    }
    Ok(rows)
}

pub(crate) struct PoolOptions {
    pub spelling: bool,
    pub multiple: bool,
    pub prepare: bool,
    pub strict_private: bool,
}

pub async fn build_pool(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    ctx: &LearningContext,
    custom: &[Candidate],
    spelling: bool,
    multiple: bool,
    prepare: bool,
) -> Result<CandidatePool, AppError> {
    configured_pool(
        tx,
        sources,
        ctx,
        custom,
        PoolOptions {
            spelling,
            multiple,
            prepare,
            strict_private: false,
        },
        None,
        None,
    )
    .await
}

pub(crate) type MeaningSelections =
    HashMap<(Uuid, Uuid), sqlx::types::Json<crate::wordlists::dto::WordlistMeaningSelection>>;

pub(crate) async fn configured_pool(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    ctx: &LearningContext,
    custom: &[Candidate],
    options: PoolOptions,
    targets: Option<&HashSet<LearningTarget>>,
    selections: Option<&MeaningSelections>,
) -> Result<CandidatePool, AppError> {
    let PoolOptions {
        spelling: include_spelling,
        multiple: include_multi_select,
        prepare: prepare_multiselect_review,
        strict_private,
    } = options;
    crate::question_bank::source::validate_context(&ctx.cefr_level, &ctx.english_variant)?;
    let mut base = build_with_policy(sources, ctx, false, true)?;
    let dialect = if ctx.english_variant == "BrE" {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    let materials = load_materials(sources, ctx);
    let mut catalog = catalogue::Catalogue::load_for_targets(
        tx,
        &materials,
        custom,
        ctx,
        include_multi_select,
        if include_multi_select { None } else { targets },
    )
    .await?;
    let policy = if catalog.private && include_multi_select {
        curated::Policy::load(tx).await?
    } else {
        curated::Policy::default()
    };
    base.candidates.extend(custom.iter().cloned());
    base.restrict_targets(targets);
    use crate::learning_tasks::plans::{dto::PracticeQuestionType as Kind, readiness::TypeSupply};
    let mut eligible = Vec::new();
    let mut spellable = 0;
    let mut selectables = 0;
    use crate::question_bank::list_choices;
    let mut list = if include_multi_select {
        list_choices::Pool::for_sources(tx, sources, ctx).await?
    } else {
        list_choices::Pool::default()
    };
    list.prepare = prepare_multiselect_review;
    let mut preparations = prepare_multiselect_review.then(BTreeMap::new);
    for mut candidate in base.candidates {
        let unit = candidate
            .entry_id
            .zip(candidate.pos_id)
            .zip(candidate.sense_id)
            .and_then(|((entry, pos), sense)| materials.get(&(entry, pos, sense)));
        // Restrict only the clues, not the rival catalogue. Each membership
        // may have a different scope for the same published sense.
        let spell = if let (Some(selections), Some(entry)) = (selections, candidate.entry_id) {
            sources
                .iter()
                .filter(|s| s.entry_id == entry)
                .find_map(|source| {
                    let selected = selections.get(&(source.wordlist_id, entry));
                    if selected.is_some_and(|s| s.publication_id != source.publication_id) {
                        return None;
                    }
                    let clue = catalog.spelling(
                        &candidate,
                        unit,
                        selected.map(|s| s.definition_ids.as_slice()),
                    )?;
                    candidate.source_wordlist_id = source.wordlist_id;
                    candidate.source_revision = source.revision;
                    candidate.source_membership_id = source.membership_id;
                    candidate.source_public_generation = source.public_generation;
                    Some(clue)
                })
        } else {
            catalog.spelling(&candidate, unit, None)
        }
        .filter(|(prompt, _)| !candidate.answer.keys.iter().any(|key| leaks(prompt, key)));
        let generated = if include_multi_select && list.applies(&candidate) {
            match list
                .preview(tx, &mut candidate, ctx, list_choices::Direction::Multi)
                .await?
            {
                Ok(()) => Ok(vec![
                    candidate
                        .answer
                        .multi_select
                        .take()
                        .expect("validated wordlist selection"),
                ]),
                Err(e) => Err(e),
            }
        } else if include_multi_select && let Some(m) = unit {
            let mut result = selection::multi_select(
                tx,
                &mut catalog,
                m,
                &candidate,
                dialect,
                &ctx.cefr_level,
                preparations.as_mut(),
            )
            .await?;
            if let Ok(templates) = &mut result {
                templates.retain(|s| policy.allows(s, true));
                if templates.is_empty() {
                    result = Err("insufficient_distractors")
                }
            }
            if strict_private
                && ctx.cefr_level == "B1"
                && ctx.english_variant == "AmE"
                && matches!(
                    result,
                    Err("evidence_incomplete" | "insufficient_distractors")
                )
                && let Some(template) = policy.fallback(tx, &mut catalog, m, &materials).await?
            {
                result = Ok(vec![template]);
            }
            result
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
    // A bulk Kaikki import can finish between loading target and candidate evidence.
    // Reject the mixed read before enqueuing work or freezing questions.
    if include_multi_select
        && review::evidence_revision(tx, catalog.contrast.revision()).await?
            != catalog.evidence_revision
    {
        return Err(crate::learning_tasks::repository::conflict(
            "词典来源已变化，请重新预览",
        ));
    }
    // Lock shared queue rows in key order even when learners preview their lists in different orders.
    for (key, preparation) in preparations.into_iter().flatten() {
        if review::enqueue(tx, &key, &preparation).await? {
            for unit in preparation.units {
                if let Some(reason) = base.choice_failures.get_mut(&unit) {
                    "preparing_distractors".clone_into(reason);
                }
            }
        }
    }
    list.queue.flush(tx).await?;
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
            list_scoped: false,
            evidence: None,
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
