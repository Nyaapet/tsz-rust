use super::*;
use crate::question_bank::dto::QuestionCandidate;
use catalogue::Catalogue;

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
    let mut matched = None;
    for form in &material.pos.forms {
        if material.content.excluded_form_ids.contains(&form.id)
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
                if matched.is_some_and(|(a, b, id, _)| (a, b, id) != (at, end, form.id)) {
                    return None;
                }
                matched = Some((at, end, form.id, spelling));
            }
        }
    }
    let (at, end, form, spelling) = matched?;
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
    if !neutral(&text[..at]) || !neutral(&text[end..]) {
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

fn english_glosses(sense: &WordSenseV3, dialect: Dialect) -> HashSet<String> {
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

/// Require affirmative contrast information. A shared POS or a failed dictionary
/// lookup by itself can never turn an unknown option into a graded wrong answer.
fn wrong_quality(
    catalog: &Catalogue,
    m: &Material<'_>,
    positive: &[QuestionCandidate],
    c: &QuestionCandidate,
) -> Option<u16> {
    let c_ev = &catalog.distractor_semantics.evidence[&c.accepted_spellings];
    let contrasts = || {
        m.content
            .meanings
            .pos
            .iter()
            .flat_map(|pos| &pos.senses)
            .flat_map(|sense| &sense.relations)
            .filter(|row| {
                row.relation == "contrast" && row.target_word_id == Some(c.source.entry_id)
            })
    };
    let has_contrast = catalog.contrast_entries.contains(&c.source.entry_id);
    if has_contrast
        && (!contrasts().any(|row| row.target_sense_id == Some(c.source.sense_id))
            || catalog.contrast_publications.get(&(
                m.publication,
                c.source.entry_id,
                c.source.sense_id,
            )) != Some(&c.source.publication_id))
    {
        return None;
    }
    let mut best = 0;
    let mut all_curated = true;
    let mut all_aligned = true;
    for a in positive {
        if conflicts(a, c) || catalog.equivalent_labels(a, c) || catalog.synonyms(a, c) {
            return None;
        }
        let a_ev = &catalog.positive_semantics.evidence[&a.accepted_spellings];
        let sense = m.meanings.senses.iter().find(|s| s.id == a.source.sense_id);
        let curated = sense.is_some_and(|s| {
            s.relations.iter().any(|r| {
                r.bound_target() == Some((c.source.entry_id, c.source.sense_id))
                    && (r.relation == "antonym"
                        || (r.relation == "contrast"
                            && catalog.contrast_publications.get(&(
                                m.publication,
                                c.source.entry_id,
                                c.source.sense_id,
                            )) == Some(&c.source.publication_id)))
            })
        });
        all_curated &= curated;
        if a_ev.complete
            && c_ev.complete
            && (a_ev.conflicts(c_ev, a, c) || c_ev.conflicts(a_ev, c, a))
        {
            return None;
        }
        let aligned = catalog.positive_semantics.contexts[&a.candidate_ref]
            .as_ref()
            .zip(catalog.distractor_semantics.contexts[&c.candidate_ref].as_ref());
        all_aligned &= aligned.is_some();
        if let Some((ctx, other)) = aligned {
            best = best.max(ctx.quality(a, other, c).unwrap_or(0));
        }
    }
    if has_contrast && !all_curated {
        None
    } else if all_curated {
        Some(200)
    } else {
        (all_aligned && best > 0).then_some(best)
    }
}

fn choose_wrong<'a>(
    catalog: &Catalogue,
    m: &Material<'_>,
    positive: &[QuestionCandidate],
    candidates: &'a [QuestionCandidate],
    level: &str,
    limit: usize,
) -> Vec<&'a QuestionCandidate> {
    let mut ranked: Vec<_> = candidates
        .iter()
        .filter_map(|c| wrong_quality(catalog, m, positive, c).map(|q| (q, c)))
        .collect();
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
) -> Result<Result<Vec<MultiSelectSnapshot>, &'static str>, AppError> {
    let ids: BTreeSet<_> = material.clues.iter().filter_map(|c| c.structure).collect();
    let mut templates = Vec::new();
    let mut failure = "missing_structure";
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
        let mut shown = Vec::new();
        for row in &all {
            if shown.iter().all(|prev| {
                independent(prev, row, material, dialect)
                    && !catalog.equivalent_labels(prev, row)
                    && !catalog.same_dictionary_sense(prev, row)
            }) {
                shown.push(row.clone());
                if shown.len() == 3 {
                    break;
                }
            }
        }
        if shown.len() < 2 {
            continue;
        }
        failure = "insufficient_distractors";
        let possible: Vec<_> = catalog
            .rows
            .iter()
            .filter(|r| {
                r.part_of_speech == material.pos.pos
                    && r.source.entry_id != material.entry
                    && within_level(&r.level, level)
                    && all.iter().all(|p| !conflicts(p, r))
            })
            .cloned()
            .collect();
        catalog.prepare_evidence(tx, &possible, false).await?;
        let wrong_limit =
            2 + usize::from((id.as_bytes()[15] ^ material.sense.id.as_bytes()[15]) & 1);
        let wrong = choose_wrong(catalog, material, &all, &possible, level, wrong_limit);
        if wrong.len() < 2 {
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
        let snapshot = MultiSelectSnapshot {
            structure_id: id,
            prompt: frame.text.to_owned(),
            highlight_start: frame.start,
            highlight_end: frame.end,
            options,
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
        Err(failure)
    } else {
        Ok(templates)
    })
}
