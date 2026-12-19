use super::*;
use crate::question_bank::{dto::QuestionCandidate, semantics::NounKind};
use catalogue::Catalogue;
pub(crate) mod curated;

struct Frame<'a> {
    id: Uuid,
    text: &'a str,
    start: usize,
    end: usize,
    form: Uuid,
    spelling: &'a str,
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '\'' | '’' | '-' | '_')
}

fn frame<'a>(material: &'a Material<'_>, id: Uuid, dialect: Dialect) -> Option<Frame<'a>> {
    let structure = material
        .meanings
        .grammar_structures
        .iter()
        .find(|g| g.id == id)?;
    let variant = structure
        .variants
        .iter()
        .find(|v| v.dialect == dialect)
        .or_else(|| {
            structure
                .variants
                .iter()
                .find(|v| v.dialect == Dialect::Common)
        })?;
    let text = variant.content.text().trim();
    if text.is_empty() || text.chars().count() > 500 {
        return None;
    }
    // A reviewed structure may list singular and plural forms ("a cat / cats").
    // Only use one complete alternative if every part independently refers to
    // an eligible form; otherwise a slash could conceal a different construction.
    let alternatives: Vec<_> = text.split(" / ").map(str::trim).collect();
    if alternatives.len() > 4 {
        return None;
    }
    let mut valid = alternatives
        .iter()
        .map(|text| frame_alternative(material, id, text, dialect));
    let first = valid.next()??;
    valid
        .all(|alternative| alternative.is_some())
        .then_some(first)
}

fn frame_alternative<'a>(
    material: &'a Material<'_>,
    id: Uuid,
    text: &'a str,
    dialect: Dialect,
) -> Option<Frame<'a>> {
    // Only a verified occurrence of an eligible form can be highlighted. All alternatives
    // for the same surface must agree on its position and on which senses it can express.
    locate_form(material, id, text, dialect, true, None)
}

fn locate_form<'a>(
    material: &'a Material<'_>,
    id: Uuid,
    text: &'a str,
    dialect: Dialect,
    require_neutral: bool,
    linked_form: Option<Uuid>,
) -> Option<Frame<'a>> {
    let mut matched = None;
    for form in &material.pos.forms {
        if linked_form.is_some_and(|id| id != form.id)
            || material.content.excluded_form_ids.contains(&form.id)
            || !allowed_form_senses(material.pos, &material.content.meanings, form.id)
                .any(|s| s.id == material.sense.id)
        {
            continue;
        }
        for v in form
            .regional_variants
            .variants()
            .into_iter()
            .filter(|v| v.dialect == dialect || v.dialect == Dialect::Common)
        {
            let spelling = v.spelling.trim();
            if spelling.is_empty() {
                continue;
            }
            // ASCII folding leaves UTF-8 byte offsets intact. Other spellings require exact case.
            let folded = text.to_ascii_lowercase();
            for (at, _) in folded.match_indices(&spelling.to_ascii_lowercase()) {
                let end = at + spelling.len();
                let (before, after) = (&text[..at], &text[end..]);
                if before.chars().next_back().is_some_and(word_char)
                    || after.chars().next().is_some_and(word_char)
                {
                    continue;
                }
                if let Some((prev_start, prev_end, prev_id, _)) = matched {
                    if (prev_start, prev_end) != (at, end) || require_neutral && prev_id != form.id
                    {
                        return None;
                    }
                    // A contextual sentence highlights one surface occurrence.
                    // Past tense and past participle may share that surface.
                    if prev_id <= form.id {
                        continue;
                    }
                }
                matched = Some((at, end, form.id, spelling));
            }
        }
    }
    let (at, end, form, spelling) = matched?;
    if require_neutral && !neutral_context(&text[..at], &text[end..]) {
        return None;
    }
    Some(Frame {
        id,
        text,
        form,
        spelling,
        start: text[..at].chars().count(),
        end: text[..end].chars().count(),
    })
}

/// Skill prompts and replay share the complete word/phrase and approved form checks.
/// Every spelling match is tied to a form allowed for this exact sense.
pub(in crate::learning_tasks) fn locate_usage(
    source: &LearningSource,
    target: &QuestionSource,
    dialect: Dialect,
    text: &str,
    structure: Option<Uuid>,
    neutral: bool,
    linked_form: Option<Uuid>,
) -> Option<(Uuid, crate::learning_tasks::dto::LearningUsage)> {
    let pos = source
        .content
        .forms
        .pos
        .iter()
        .find(|p| p.pos_id == target.pos_id)?;
    let meanings = source
        .content
        .meanings
        .pos
        .iter()
        .find(|p| p.pos_id == target.pos_id)?;
    let sense = meanings.senses.iter().find(|s| s.id == target.sense_id)?;
    let material = Material {
        entry: source.entry_id,
        publication: source.publication_id,
        archive_generation: source.archive_generation,
        content: &source.content,
        pos,
        meanings,
        sense,
        clues: Vec::new(),
    };
    let f = if neutral {
        frame(&material, structure?, dialect)?
    } else {
        if !(1..=500).contains(&text.chars().count()) {
            return None;
        }
        locate_form(
            &material,
            structure.unwrap_or_default(),
            text,
            dialect,
            false,
            linked_form,
        )?
    };
    let usage = crate::learning_tasks::dto::LearningUsage {
        text: f.text.into(),
        highlight_start: f.start,
        highlight_end: f.end,
        is_sentence: structure.is_none().then_some(true),
    };
    Some((f.form, usage))
}

pub(in crate::learning_tasks) fn neutral_context(before: &str, after: &str) -> bool {
    // A content word can narrow a polysemous frame ("draw a picture"). A shared structure
    // binding alone cannot prove all senses apply to that example; leave it unassessed.
    let neutral = |s: &str| {
        s.split(|c: char| !word_char(c))
            .filter(|w| !w.is_empty())
            .all(|w| {
                matches!(
                    w.to_ascii_lowercase().as_str(),
                    "a" | "an"
                        | "the"
                        | "to"
                        | "of"
                        | "on"
                        | "in"
                        | "at"
                        | "for"
                        | "with"
                        | "from"
                        | "by"
                        | "as"
                        | "into"
                        | "subject"
                        | "object"
                        | "noun"
                        | "adjective"
                        | "adverb"
                        | "verb"
                        | "something"
                        | "somebody"
                        | "someone"
                        | "somewhere"
                        | "sb"
                        | "sth"
                        | "s"
                        | "v"
                        | "n"
                        | "adj"
                        | "adv"
                        | "np"
                        | "vp"
                )
            })
    };
    neutral(before) && neutral(after)
}

pub(crate) fn english_glosses(sense: &WordSenseV3, dialect: Dialect) -> HashSet<String> {
    use crate::lexicon::dto::{DialectVariantRichTextSlotV3, EnglishTextV3};
    sense
        .definitions
        .iter()
        .filter_map(|d| {
            let WordDefinitionV3::EnDefinition { content, .. } = d else {
                return None;
            };
            let variant = match content {
                EnglishTextV3::Unified { common } => common,
                EnglishTextV3::Distinguish { uk, us, .. } => {
                    let slot = if dialect == Dialect::Uk { uk } else { us };
                    let DialectVariantRichTextSlotV3::Ready { variant } = slot else {
                        return None;
                    };
                    variant
                }
            };
            let text = key_v1(variant.value.text())
                .trim_end_matches(['.', '!', '?'])
                .trim()
                .to_owned();
            (!text.is_empty()).then_some(text)
        })
        .collect()
}

fn independent(
    a: &QuestionCandidate,
    b: &QuestionCandidate,
    material: &Material<'_>,
    dialect: Dialect,
) -> bool {
    let senses = &material.meanings.senses;
    let (Some(first), Some(second)) = (
        senses.iter().find(|s| s.id == a.source.sense_id),
        senses.iter().find(|s| s.id == b.source.sense_id),
    ) else {
        return false;
    };
    if !english_glosses(first, dialect).is_disjoint(&english_glosses(second, dialect)) {
        return false;
    }
    a.source.sense_id != b.source.sense_id
        && !meanings_overlap(&a.definition, &b.definition)
        && !material
            .meanings
            .senses
            .iter()
            .filter(|s| s.id == a.source.sense_id || s.id == b.source.sense_id)
            .any(|s| {
                s.relations.iter().any(|r| {
                    r.relation == "synonym"
                        && r.bound_target()
                            == Some((
                                material.entry,
                                if s.id == a.source.sense_id {
                                    b.source.sense_id
                                } else {
                                    a.source.sense_id
                                },
                            ))
                })
            })
}

fn positives(
    catalog: &Catalogue,
    material: &Material<'_>,
    frame: &Frame<'_>,
    level: &str,
) -> Vec<QuestionCandidate> {
    let mut options = Vec::new();
    for sense in allowed_form_senses(material.pos, &material.content.meanings, frame.form)
        .filter(|s| within_level(&s.level, level))
    {
        // The chosen definition must itself reference this structure. Other definitions
        // in the same sense may be graded at another level or refer to another frame.
        for d in definitions(sense, level) {
            let WordDefinitionV3::ZhDefinition {
                id,
                grammar_structure_id: Some(gid),
                ..
            } = d
            else {
                continue;
            };
            if *gid != frame.id {
                continue;
            }
            let source = QuestionSource {
                entry_id: material.entry,
                publication_id: material.publication,
                pos_id: material.pos.pos_id,
                sense_id: sense.id,
                definition_id: *id,
                form_id: frame.form,
            };
            if let Some(row) = catalog.positives.get(&(source, frame.spelling.to_owned())) {
                options.push(row.clone());
                break;
            }
        }
    }
    options.sort_by_key(|r| (r.source.sense_id != material.sense.id, r.source.sense_id));
    options
}

struct Inventory {
    legacy: Option<HashSet<NounKind>>,
    sourced: Option<Vec<contrast::Reading>>,
    known_readings: Vec<contrast::Reading>,
    positive_readings: HashMap<Uuid, contrast::Reading>,
}

fn validate_positives(
    catalog: &Catalogue,
    material: &Material<'_>,
    frame: &Frame<'_>,
    positive: &[QuestionCandidate],
    dialect: Dialect,
) -> Result<(), &'static str> {
    let incomplete_publication = material
        .content
        .meanings
        .pos
        .iter()
        .any(|pos| pos.pos_id != material.pos.pos_id && !pos.senses.is_empty())
        || allowed_form_senses(material.pos, &material.content.meanings, frame.form)
            .any(|sense| !positive.iter().any(|row| row.source.sense_id == sense.id));
    let mut ambiguous_labels = false;
    for (index, row) in positive.iter().enumerate() {
        let evidence = &catalog.positive_semantics.evidence[&row.accepted_spellings];
        if positive[..index].iter().any(|prev| {
            !independent(prev, row, material, dialect)
                || evidence.overlaps_positive(prev, catalog.terms(prev), row, catalog.terms(row))
        }) {
            return Err("overlapping_correct_options");
        }
        ambiguous_labels |= positive[..index]
            .iter()
            .any(|prev| catalog.equivalent_labels(prev, row));
    }
    if incomplete_publication || ambiguous_labels {
        return Err("evidence_incomplete");
    }
    Ok(())
}

fn target_inventory(
    catalog: &Catalogue,
    material: &Material<'_>,
    frame: &Frame<'_>,
    positive: &[QuestionCandidate],
    dialect: Dialect,
) -> Result<Inventory, &'static str> {
    validate_positives(catalog, material, frame, positive, dialect)?;
    use contrast::Relation;
    let mut readings = HashMap::new();
    let mut known_readings = Vec::new();
    let mut sourced = Some(Vec::new());
    let mut legacy = Some(HashSet::new());
    let mut positive_kinds = HashSet::new();
    for row in positive {
        let evidence = &catalog.positive_semantics.evidence[&row.accepted_spellings];
        known_readings.extend(catalog.contrast.readings(row));
        if let Some(reading) = catalog.contrast.align(row, evidence, catalog.terms(row)) {
            if readings
                .values()
                .any(|prior| reading.compare(prior) == Relation::Overlap)
            {
                return Err("overlapping_correct_options");
            }
            if sourced.is_some() {
                sourced = sourced
                    .filter(|_| {
                        readings
                            .values()
                            .all(|prior| reading.compare(prior) == Relation::Distinct)
                    })
                    .zip(catalog.contrast.inventory(row, evidence))
                    .map(|(mut inventory, more)| {
                        inventory.extend(more);
                        inventory
                    });
            }
            readings.insert(row.source.sense_id, reading);
        } else {
            sourced = None;
        }

        if let Some(kinds) = &mut legacy {
            if let Some(inventory) = evidence
                .aligned_noun_kind(row, catalog.terms(row))
                .filter(|kind| positive_kinds.insert(*kind))
                .and_then(|_| evidence.noun_inventory())
            {
                kinds.extend(inventory);
            } else {
                legacy = None;
            }
        }
    }
    if legacy.is_none() && sourced.is_none() {
        return Err("evidence_incomplete");
    }
    Ok(Inventory {
        legacy,
        sourced,
        known_readings,
        positive_readings: readings,
    })
}

fn conflicts(a: &QuestionCandidate, b: &QuestionCandidate) -> bool {
    a.accepted_spellings.iter().chain([&a.spelling]).any(|x| {
        b.accepted_spellings
            .iter()
            .chain([&b.spelling])
            .any(|y| key_v1(x) == key_v1(y))
    }) || a
        .other_definitions
        .iter()
        .chain([&a.definition])
        .any(|d| meanings_overlap(d, &b.definition))
        || b.other_definitions
            .iter()
            .any(|d| meanings_overlap(d, &a.definition))
}

/// Every known target reading must denote a different kind of thing from the
/// candidate. Similarity and model verdicts never supply this contrast.
fn wrong_quality(
    catalog: &Catalogue,
    positive: &[QuestionCandidate],
    inventory: &Inventory,
    c: &QuestionCandidate,
) -> Result<u16, &'static str> {
    let c_ev = &catalog.distractor_semantics.evidence[&c.accepted_spellings];
    use contrast::Relation;
    let reading = catalog.contrast.align(c, c_ev, catalog.terms(c));
    if reading.as_ref().is_some_and(|candidate| {
        inventory
            .known_readings
            .iter()
            .any(|target| target.compare(candidate) == Relation::Overlap)
    }) {
        return Err("overlapping_synset");
    }
    let sourced = inventory.sourced.as_ref().zip(reading.as_ref());
    let formally_distinct = sourced.is_some_and(|(target, candidate)| {
        target
            .iter()
            .all(|reading| reading.compare(candidate) == Relation::Distinct)
    });
    let legacy_distinct = inventory
        .legacy
        .as_ref()
        .zip(c_ev.aligned_noun_kind(c, catalog.terms(c)))
        .is_some_and(|(kinds, kind)| !kinds.contains(&kind));
    if !formally_distinct && !legacy_distinct {
        return Err(if reading.is_none() {
            "candidate_unaligned"
        } else {
            "missing_exclusion"
        });
    }
    for a in positive {
        let a_ev = &catalog.positive_semantics.evidence[&a.accepted_spellings];
        if conflicts(a, c)
            || catalog.equivalent_labels(a, c)
            || catalog.synonyms(a, c)
            || a_ev.conflicts(c_ev, a, c)
            || c_ev.conflicts(a_ev, c, a)
        {
            return Err("whole_entry_conflict");
        }
    }
    let mut best = 0;
    for a in visible_correct_options(positive) {
        let dictionary_quality = catalog.positive_semantics.contexts[&a.candidate_ref]
            .as_ref()
            .zip(catalog.distractor_semantics.contexts[&c.candidate_ref].as_ref())
            .map_or(0, |(ctx, other)| {
                ctx.quality(a, other, c).unwrap_or(0) + ctx.topic_quality(other)
            });
        let formal_quality = inventory
            .positive_readings
            .get(&a.source.sense_id)
            .zip(reading.as_ref())
            .map_or(0, |(target, candidate)| target.topic_quality(candidate));
        best = best.max(dictionary_quality + formal_quality);
    }
    (best > 0).then_some(best).ok_or("missing_topic")
}

const CONTEXTUAL_WRONG_OPTIONS: usize = 3;

pub(super) async fn contextual_single(
    tx: &mut Tx<'_>,
    catalog: &mut Catalogue,
    material: &Material<'_>,
    structure_id: Uuid,
    dialect: Dialect,
    ctx: &LearningContext,
) -> Result<ContextualSingleReplayRow, AppError> {
    let prompt = material
        .meanings
        .grammar_structures
        .iter()
        .find(|s| s.id == structure_id)
        .and_then(|s| {
            s.variants
                .iter()
                .find(|v| v.dialect == dialect)
                .or_else(|| s.variants.iter().find(|v| v.dialect == Dialect::Common))
        })
        .map(|v| v.content.text().trim())
        .unwrap_or_default();
    let failure = |reason| ContextualSingleReplayRow {
        prompt: prompt.to_owned(),
        reason: Some(reason),
        choice: None,
        target_synset: None,
        candidates: Vec::new(),
    };
    if !(3..=500).contains(&prompt.chars().count()) {
        return Ok(failure("unverified_example"));
    }
    let Some(frame) = locate_form(material, structure_id, prompt, dialect, false, None) else {
        return Ok(failure("unverified_example"));
    };
    let level = &ctx.cefr_level;
    let all = positives(catalog, material, &frame, "C2");
    let [target] = all.as_slice() else {
        return Ok(failure("expected_one_correct_meaning"));
    };
    if !within_level(&target.level, level) {
        return Ok(failure("target_ineligible"));
    }

    // Test the complete publication inventory (all POS, including meanings
    // whose definition is above this learner's current level).
    let sources: Vec<_> = material
        .content
        .meanings
        .pos
        .iter()
        .flat_map(|pos| {
            pos.senses.iter().map(move |sense| QuestionSource {
                pos_id: pos.pos_id,
                sense_id: sense.id,
                ..target.source.clone()
            })
        })
        .collect();
    let attested =
        review_evidence::unique_example_meaning(tx, &sources, &ctx.english_variant, prompt).await?;
    if attested != Some(target.source.sense_id) {
        return Ok(failure("unverified_example"));
    }

    catalog.prepare_evidence(tx, &all, true).await?;
    catalog.contrast.prepare(tx, &all).await?;
    let target_evidence = &catalog.positive_semantics.evidence[&target.accepted_spellings];
    let Some(reading) = catalog
        .contrast
        .align(target, target_evidence, catalog.terms(target))
    else {
        return Ok(failure("target_unaligned"));
    };
    let target_synset = Some(reading.id.clone());
    let inventory = Inventory {
        legacy: None,
        sourced: Some(vec![reading.clone()]),
        known_readings: catalog.contrast.readings(target),
        positive_readings: HashMap::from([(target.source.sense_id, reading)]),
    };

    let related = catalog.thematic_candidates(tx, &all, level).await?;
    let mut seen = HashSet::new();
    let possible: Vec<_> = catalog
        .rows
        .iter()
        .chain(&related)
        .filter(|row| {
            row.part_of_speech == target.part_of_speech
                && row.source.entry_id != target.source.entry_id
                && within_level(&row.level, level)
                && seen.insert(row.source.clone())
        })
        .cloned()
        .collect();
    catalog.prepare_evidence(tx, &possible, false).await?;
    catalog.contrast.prepare(tx, &possible).await?;
    let assessed: Vec<_> = possible
        .iter()
        .map(|candidate| {
            (
                wrong_quality(catalog, &all, &inventory, candidate),
                candidate,
            )
        })
        .collect();
    let ranked = assessed
        .iter()
        .filter_map(|(quality, candidate)| quality.ok().map(|score| (score, *candidate)))
        .collect();
    let wrong = pick_ranked(catalog, ranked, level, CONTEXTUAL_WRONG_OPTIONS);
    let mut candidates: Vec<_> = assessed
        .into_iter()
        .map(|(quality, candidate)| ContextualSingleCandidateAudit {
            spelling: candidate.spelling.clone(),
            definition: candidate.definition.clone(),
            synset: catalog
                .contrast
                .align(
                    candidate,
                    &catalog.distractor_semantics.evidence[&candidate.accepted_spellings],
                    catalog.terms(candidate),
                )
                .map(|reading| reading.id),
            outcome: match quality {
                Err(reason) => reason,
                Ok(_)
                    if wrong.len() == CONTEXTUAL_WRONG_OPTIONS
                        && wrong.iter().any(|row| row.source == candidate.source) =>
                {
                    "selected"
                }
                Ok(_) => "eligible",
            },
        })
        .collect();
    candidates.sort_by(|a, b| {
        (&a.spelling, &a.definition, &a.synset, a.outcome).cmp(&(
            &b.spelling,
            &b.definition,
            &b.synset,
            b.outcome,
        ))
    });
    if wrong.len() != CONTEXTUAL_WRONG_OPTIONS {
        return Ok(ContextualSingleReplayRow {
            target_synset,
            candidates,
            ..failure("insufficient_distractors")
        });
    }

    use crate::question_bank::dto::{BankQuestionContent, BankQuestionOption};
    use crate::question_bank::learning::ChoiceSnapshot;
    let options: Vec<_> = std::iter::once(target)
        .chain(wrong)
        .enumerate()
        .map(|(i, row)| BankQuestionOption {
            option_id: format!("option-{i}"),
            candidate: row.clone(),
            explanation: String::new(),
        })
        .collect();
    let options_for_choice = options
        .iter()
        .map(|option| crate::learning_tasks::dto::LearningOption {
            option_id: option.option_id.clone(),
            spelling: option.candidate.spelling.clone(),
        })
        .collect();
    let correct_option_id = options[0].option_id.clone();
    Ok(ContextualSingleReplayRow {
        prompt: prompt.to_owned(),
        reason: None,
        target_synset,
        candidates,
        choice: Some(ChoiceSnapshot {
            usage: None,
            usage_translation: None,
            deferred: false,
            question_id: structure_id,
            revision: 1,
            content: BankQuestionContent {
                target: target.clone(),
                prompt: prompt.to_owned(),
                question_level: level.clone(),
                answer_profile: ctx.english_variant.clone(),
                explanation: target.definition.clone(),
                options,
                correct_option_id: correct_option_id.clone(),
                concerns: Vec::new(),
            },
            options: options_for_choice,
            correct_option_id,
            strategy_version: None,
            supplemental_entries: Vec::new(),
        }),
    })
}

fn choose_wrong<'a>(
    catalog: &Catalogue,
    positive: &[QuestionCandidate],
    inventory: &Inventory,
    candidates: &'a [QuestionCandidate],
    level: &str,
    limit: usize,
) -> Vec<&'a QuestionCandidate> {
    let ranked = candidates
        .iter()
        .filter_map(|c| {
            wrong_quality(catalog, positive, inventory, c)
                .ok()
                .map(|q| (q, c))
        })
        .collect();
    pick_ranked(catalog, ranked, level, limit)
}

fn pick_ranked<'a>(
    catalog: &Catalogue,
    mut ranked: Vec<(u16, &'a QuestionCandidate)>,
    level: &str,
    limit: usize,
) -> Vec<&'a QuestionCandidate> {
    let mut picked: Vec<&QuestionCandidate> = Vec::new();
    while picked.len() < limit {
        // Prefer informative contrasts; penalise redundant semantic neighbourhoods
        // among the errors, then use level, local-list membership and stable candidate id.
        let next = ranked
            .iter()
            .enumerate()
            .filter(|(_, (_, c))| {
                picked.iter().all(|p| {
                    p.source.entry_id != c.source.entry_id
                        && !conflicts(p, c)
                        && !catalog.equivalent_labels(p, c)
                        && !catalog.synonyms(p, c)
                })
            })
            .max_by_key(|(_, (q, c))| {
                let redundancy = picked
                    .iter()
                    .filter_map(|p| {
                        let prior =
                            catalog.distractor_semantics.contexts[&p.candidate_ref].as_ref()?;
                        prior.quality(
                            p,
                            catalog.distractor_semantics.contexts[&c.candidate_ref].as_ref()?,
                            c,
                        )
                    })
                    .max()
                    .unwrap_or(0);
                (
                    i32::from(*q) - i32::from(redundancy) / 2,
                    std::cmp::Reverse(
                        rank(level)
                            .unwrap_or(0)
                            .abs_diff(rank(&c.level).unwrap_or(0)),
                    ),
                    catalog.local.contains(&c.source.entry_id),
                    std::cmp::Reverse(&c.candidate_ref),
                )
            })
            .map(|(i, _)| i);
        let Some(i) = next else { break };
        picked.push(ranked.swap_remove(i).1);
    }
    picked
}

pub(super) async fn multi_select(
    tx: &mut Tx<'_>,
    catalog: &mut Catalogue,
    material: &Material<'_>,
    candidate: &Candidate,
    dialect: Dialect,
    level: &str,
    mut preparations: Option<&mut BTreeMap<Vec<u8>, review::Preparation>>,
) -> Result<Result<Vec<MultiSelectSnapshot>, &'static str>, AppError> {
    let ids: BTreeSet<_> = material.clues.iter().filter_map(|c| c.structure).collect();
    let mut templates = Vec::new();
    let mut failure = "missing_structure";
    let mut preparing_review = false;
    for id in ids {
        let Some(frame) = frame(material, id, dialect) else {
            continue;
        };
        if failure == "missing_structure" {
            failure = "insufficient_correct_options";
        }
        let all = positives(catalog, material, &frame, level);
        if !all
            .first()
            .is_some_and(|r| r.source.sense_id == material.sense.id)
        {
            continue;
        }
        if all.len() < 2 {
            continue;
        }
        catalog.prepare_evidence(tx, &all, true).await?;
        catalog.contrast.prepare(tx, &all).await?;
        let inventory = match target_inventory(catalog, material, &frame, &all, dialect) {
            Ok(inventory) => inventory,
            Err(reason) => {
                if failure == "insufficient_correct_options"
                    || reason == "overlapping_correct_options" && failure == "evidence_incomplete"
                {
                    failure = reason;
                }
                continue;
            }
        };
        let shown = visible_correct_options(&all);
        failure = "insufficient_distractors";
        let context = review::Context::for_frame(
            material,
            id,
            frame.spelling,
            frame.text,
            level,
            &all,
            &catalog.evidence_revision,
        );
        let review_key = context.as_ref().map(review::Context::key).transpose()?;
        let outcome = review_key
            .as_ref()
            .and_then(|key| catalog.reviews.get(key))
            .cloned();
        let paused = outcome.as_ref().is_some_and(|(result, _)| result.paused);
        let preparing = outcome.as_ref().is_some_and(|(_, preparing)| *preparing);
        let can_consider = |r: &QuestionCandidate| {
            r.part_of_speech == material.pos.pos
                && r.source.entry_id != material.entry
                && within_level(&r.level, level)
                && all.iter().all(|p| !conflicts(p, r))
        };
        let mut possible: Vec<_> = catalog
            .rows
            .iter()
            .filter(|r| can_consider(r))
            .cloned()
            .collect();
        let mut approved = HashSet::new();
        let mut refresh = None;
        if let Some((result, _)) = outcome.filter(|(result, _)| !result.approved.is_empty()) {
            let sources: HashSet<_> = result
                .approved
                .iter()
                .map(|row| row.source.clone())
                .collect();
            let mut projected: HashMap<_, _> = catalog
                .rows
                .iter()
                .filter(|row| sources.contains(&row.source))
                .map(|row| (row.source.clone(), row.content_fingerprint.clone()))
                .collect();
            let extra: HashSet<_> = sources
                .into_iter()
                .filter(|source| !projected.contains_key(source))
                .collect();
            let additional = if extra.is_empty() {
                Vec::new()
            } else {
                catalog
                    .reviewed_candidates(tx, &extra, level, &all[0].answer_profile)
                    .await?
            };
            projected.extend(
                additional
                    .iter()
                    .map(|row| (row.source.clone(), row.content_fingerprint.clone())),
            );
            let current: Vec<_> = result
                .approved
                .iter()
                .filter(|row| projected.get(&row.source) == Some(&row.fingerprint))
                .cloned()
                .collect();
            approved.extend(current.iter().map(|row| row.source.clone()));
            if current.len() < result.approved.len() {
                refresh = Some((
                    result,
                    review::Outcome {
                        paused: false,
                        approved: current,
                        ranking: None,
                    },
                ));
            }
            possible.extend(
                additional
                    .into_iter()
                    .filter(|row| approved.contains(&row.source) && can_consider(row)),
            );
        }
        catalog.prepare_evidence(tx, &possible, false).await?;
        catalog.contrast.prepare(tx, &possible).await?;
        let wrong_limit =
            2 + usize::from((id.as_bytes()[15] ^ material.sense.id.as_bytes()[15]) & 1);
        let mut wrong = choose_wrong(catalog, &all, &inventory, &possible, level, wrong_limit);
        if wrong.len() < 2 {
            drop(wrong);
            let mut seen: HashSet<_> = possible.iter().map(|row| row.source.clone()).collect();
            let extra: Vec<_> = catalog
                .thematic_candidates(tx, shown, level)
                .await?
                .into_iter()
                .filter(|row| can_consider(row) && seen.insert(row.source.clone()))
                .collect();
            catalog.prepare_evidence(tx, &extra, false).await?;
            catalog.contrast.prepare(tx, &extra).await?;
            possible.extend(extra);
            wrong = choose_wrong(catalog, &all, &inventory, &possible, level, wrong_limit);
        }
        if wrong.len() < 2 {
            preparing_review |= preparing;
            if !paused
                && !preparing
                && let (Some(preparations), Some(key), Some(context)) =
                    (preparations.as_deref_mut(), review_key, context)
            {
                preparations
                    .entry(key)
                    .or_insert_with(|| review::Preparation {
                        context,
                        refresh,
                        units: Vec::new(),
                    })
                    .units
                    .push(candidate.unit_key.clone());
            }
            continue;
        }
        let options = shown
            .iter()
            .map(|r| (true, r))
            .chain(wrong.iter().map(|r| (false, *r)))
            .map(|(correct, r)| MultiSelectOption {
                // Never exposed to a client: materialization gives every option a fresh ID.
                option_id: r.source.definition_id.to_string(),
                definition: r.definition.clone(),
                source: r.source.clone(),
                correct,
            })
            .collect();
        let mut evidence = MultiSelectEvidence {
            reviewed: None,
            catalog_revision: catalog.evidence_revision.clone(),
            formal_revision: catalog.contrast.revision().map(str::to_owned),
            target_readings: inventory
                .sourced
                .iter()
                .flatten()
                .map(|r| r.id.clone())
                .collect(),
            options: BTreeMap::new(),
        };
        for (row, semantics) in shown
            .iter()
            .map(|r| (r, &catalog.positive_semantics))
            .chain(wrong.iter().map(|r| (*r, &catalog.distractor_semantics)))
        {
            let source = &semantics.evidence[&row.accepted_spellings];
            if let Some(dictionary_sense) = source.explicit_sense(row, catalog.terms(row)) {
                evidence.options.insert(
                    row.source.definition_id,
                    OptionEvidence {
                        dictionary_sense: dictionary_sense.clone(),
                        synset: catalog
                            .contrast
                            .align(row, source, catalog.terms(row))
                            .map(|r| r.id),
                    },
                );
            }
        }
        let snapshot = MultiSelectSnapshot {
            list_scoped: false,
            structure_id: id,
            prompt: frame.text.to_owned(),
            highlight_start: frame.start,
            highlight_end: frame.end,
            options,
            evidence: Some(evidence),
        };
        if snapshot.valid()
            && !candidate.answer.keys.is_empty()
            && !templates
                .iter()
                .any(|s: &MultiSelectSnapshot| key_v1(&s.prompt) == key_v1(&snapshot.prompt))
        {
            templates.push(snapshot);
            if templates.len() == 3 {
                break;
            }
        }
    }
    Ok(if templates.is_empty() {
        Err(if preparing_review {
            "preparing_distractors"
        } else {
            failure
        })
    } else {
        Ok(templates)
    })
}

#[test]
fn skill_examples_match_the_entire_approved_phrase() {
    use serde_json::json;
    let id = Uuid::now_v7();
    let inflected = Uuid::now_v7();
    let form = |id: Uuid, kind: &str, spelling: &str| {
        json!({
            "id":id,"form_type":kind,"regional_variants":{"mode":"common","common":{
                "id":Uuid::now_v7(),"dialect":"common","spelling":spelling,"origin":"manual","pronunciations":[]
            }}
        })
    };
    let mut source = LearningSource {
        wordlist_id:id,publication_id:id,entry_id:id,membership_id:id,public_generation:None,
        revision:1,archive_generation:0,
        content:PublishedContentV3{
            excluded_form_ids:HashSet::new(),
            forms:serde_json::from_value(json!({"pos":[{
                "pos_id":id,"pos":"verb","forms":[form(id,"base","look after"),form(inflected,"past","looked after")],
                "form_groups":[{"id":Uuid::now_v7(),"is_regular":true,"scope":"general",
                    "dialect_rules":{"spelling_mode":"unified","phonetic_mode":"unified"},
                    "members":[{"id":Uuid::now_v7(),"form_id":id},{"id":Uuid::now_v7(),"form_id":inflected}]}]
            }]})).unwrap(),
            meanings:serde_json::from_value(json!({"sense_groups":[],"pos":[{
                "pos_id":id,"grammar_structures":[],"senses":[{
                    "id":id,"sub_pos":"vt","level":"A1","depends_on_context":true,"sentences":[],
                    "definitions":[],"relations":[]
                }]
            }]})).unwrap(),
        },
    };
    let target = QuestionSource {
        entry_id: id,
        publication_id: id,
        pos_id: id,
        sense_id: id,
        form_id: id,
        definition_id: id,
    };
    let phrase = |source: &LearningSource, text: &str| {
        locate_usage(source, &target, Dialect::Uk, text, None, false, None)
    };
    let (form, usage) = phrase(&source, "Léa looked after my dog.").unwrap();
    assert_eq!(form, inflected);
    assert_eq!((usage.highlight_start, usage.highlight_end), (4, 16));
    assert!(phrase(&source, "I look at the dog.").is_none());
    assert!(phrase(&source, "I look afterwards.").is_none());
    assert!(phrase(&source, "I look after him and look after her.").is_none());
    source.content.excluded_form_ids.insert(inflected);
    assert!(phrase(&source, "Léa looked after my dog.").is_none());
}
