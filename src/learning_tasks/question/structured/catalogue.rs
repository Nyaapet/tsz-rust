//! Recall only reviewed publications. Private custom items join spelling comparisons within this task.
use super::*;
use crate::question_bank::{
    dto::QuestionCandidate,
    semantics::{Context, Evidence},
    source,
};
use std::collections::{BTreeMap, HashSet};

pub(super) struct Catalogue {
    pub(super) private: bool,
    pub rows: Vec<QuestionCandidate>,
    pub positives: HashMap<(QuestionSource, String), QuestionCandidate>,
    pub local: HashSet<Uuid>,
    pub reviews: HashMap<Vec<u8>, (review::Outcome, bool)>,
    pub contrast: contrast::Contrast,
    pub evidence_revision: Vec<u8>,
    pub positive_semantics: CandidateSemantics,
    pub distractor_semantics: CandidateSemantics,
    equivalents: HashMap<(Uuid, Uuid), Vec<String>>,
    thematic_recall: HashMap<Vec<QuestionSource>, Vec<QuestionCandidate>>,
    synonyms: HashMap<Uuid, (HashSet<Uuid>, HashSet<String>)>,
    spelling: Vec<Rival>,
    custom_spelling: Option<SpellingIndex>,
    sub_pos_names: HashMap<String, String>,
}

#[derive(Default)]
pub(super) struct CandidateSemantics {
    pub evidence: HashMap<Vec<String>, std::sync::Arc<Evidence>>,
    pub contexts: HashMap<String, Option<Context>>,
}

#[derive(Default)]
struct RecallSeed {
    keys: BTreeSet<String>,
    domains: BTreeSet<String>,
    related: BTreeSet<String>,
}

async fn unindexed_recall_seeds<'a>(
    tx: &mut Tx<'_>,
    rows: &[QuestionCandidate],
    positives: impl Iterator<Item = &'a QuestionCandidate>,
    level: &str,
    semantics: &mut CandidateSemantics,
) -> Result<Vec<serde_json::Value>, AppError> {
    let indexed: HashSet<_> = rows
        .iter()
        .filter(|r| within_level(&r.level, level))
        .flat_map(|r| {
            r.accepted_spellings
                .iter()
                .map(|s| (r.source.entry_id, r.part_of_speech.as_str(), s))
        })
        .collect();
    let mut seeds = BTreeMap::<_, RecallSeed>::new();
    for r in positives.filter(|r| within_level(&r.level, level)) {
        if r.accepted_spellings
            .iter()
            .all(|s| indexed.contains(&(r.source.entry_id, r.part_of_speech.as_str(), s)))
        {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(slot) =
            semantics.evidence.entry(r.accepted_spellings.clone())
        {
            slot.insert(
                Evidence::load_for_structure(tx, &r.accepted_spellings)
                    .await?
                    .into(),
            );
        }
        let context = semantics.evidence[&r.accepted_spellings].recall_context(&r.part_of_speech);
        let seed = seeds
            .entry((r.source.entry_id, r.part_of_speech.as_str()))
            .or_default();
        seed.keys
            .extend(r.accepted_spellings.iter().map(|s| key_v1(s)));
        seed.domains.extend(context.domains);
        seed.related.extend(context.related);
    }
    Ok(seeds.into_iter().map(|((entry, pos), seed)| serde_json::json!({
        "entry_id": entry, "part_of_speech": pos, "keys": seed.keys, "domains": seed.domains, "related": seed.related
    })).collect())
}
struct Rival {
    keys: Vec<String>,
    pos: String,
    sub_pos: Option<String>,
    glosses: Vec<String>,
    equivalents: Vec<String>,
}

// Custom spelling has a single clue, no POS and no disambiguating sub-POS.
// Only the existence of a rival matters. At equal byte lengths a substring
// match must be exact, even when the terms share a frequent prefix.
#[derive(Default)]
struct SpellingIndex {
    by_length: HashMap<usize, HashMap<String, HashSet<String>>>,
}

impl SpellingIndex {
    fn new(rivals: &[Rival]) -> Self {
        let mut index = Self::default();
        for rival in rivals {
            for gloss in rival.glosses.iter().chain(&rival.equivalents) {
                for atom in crate::question_bank::semantics::atoms(gloss) {
                    index
                        .by_length
                        .entry(atom.len())
                        .or_default()
                        .entry(atom)
                        .or_default()
                        .extend(rival.keys.iter().cloned());
                }
            }
        }
        index
    }

    fn custom_clue(&self, text: &str, keys: &[String]) -> Option<(String, Option<Uuid>)> {
        // A matching rival competes iff at least one of its answer keys is
        // missing from the target. The union preserves this test across rivals.
        let competes = |other: &HashSet<String>| other.iter().any(|k| !keys.contains(k));
        for atom in crate::question_bank::semantics::atoms(text) {
            for (&len, terms) in &self.by_length {
                let ambiguous = if len == atom.len() {
                    terms.get(&atom).is_some_and(competes)
                } else {
                    terms.iter().any(|(term, other)| {
                        crate::question_bank::semantics::translation_overlap(&atom, term)
                            && competes(other)
                    })
                };
                if ambiguous {
                    return None;
                }
            }
        }
        Some((text.to_owned(), None))
    }
}

/// An inverted lookup verifies substring/equality against whole atoms, so a frequent
/// two-character fragment cannot qualify a rival by itself.
struct GlossLookup {
    by_fragment: HashMap<String, HashSet<String>>,
}
impl GlossLookup {
    fn new(glosses: &[String]) -> Self {
        let mut by_fragment = HashMap::<_, HashSet<_>>::new();
        for atom in glosses
            .iter()
            .flat_map(|g| crate::question_bank::semantics::atoms(g))
        {
            for fragment in fragments(&atom) {
                by_fragment
                    .entry(fragment)
                    .or_default()
                    .insert(atom.clone());
            }
        }
        Self { by_fragment }
    }
    fn overlaps(&self, gloss: &str) -> bool {
        crate::question_bank::semantics::atoms(gloss)
            .iter()
            .any(|atom| {
                fragments(atom).into_iter().any(|fragment| {
                    self.by_fragment.get(&fragment).is_some_and(|terms| {
                        terms.iter().any(|t| atom.contains(t) || t.contains(atom))
                    })
                })
            })
    }
}
fn fragments(atom: &str) -> Vec<String> {
    let chars: Vec<_> = atom.chars().collect();
    if chars.len() < 2 {
        return vec![atom.into()];
    }
    chars.windows(2).map(|pair| pair.iter().collect()).collect()
}

impl Catalogue {
    pub(super) async fn load(
        tx: &mut Tx<'_>,
        materials: &HashMap<(Uuid, Uuid, Uuid), Material<'_>>,
        custom: &[Candidate],
        ctx: &LearningContext,
        multi: bool,
    ) -> Result<Self, AppError> {
        Self::load_for_targets(tx, materials, custom, ctx, multi, None).await
    }

    pub(super) async fn load_for_targets(
        tx: &mut Tx<'_>,
        materials: &HashMap<(Uuid, Uuid, Uuid), Material<'_>>,
        custom: &[Candidate],
        ctx: &LearningContext,
        multi: bool,
        spelling_targets: Option<&HashSet<LearningTarget>>,
    ) -> Result<Self, AppError> {
        let private: bool = sqlx::query_scalar(
            "SELECT nullif(current_setting('tsz.practice_run',true),'') IS NOT NULL",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let contrast = if multi {
            contrast::Contrast::open(tx).await?
        } else {
            contrast::Contrast::default()
        };
        let evidence_revision = if multi {
            review::evidence_revision(tx, contrast.revision()).await?
        } else {
            Vec::new()
        };
        let local: HashSet<Uuid> = materials.keys().map(|k| k.0).collect();
        let mut ids: BTreeSet<Uuid> = local.iter().copied().collect();
        let mut glosses = BTreeSet::new();

        // Only the requested clues and their equivalents can collide with a
        // spelling fallback. Keep every local word, relation and custom rival.
        let focus = spelling_targets.map(|targets| {
            targets
                .iter()
                .map(|&(entry, pos, sense, _)| (entry, pos, sense))
                .collect::<HashSet<_>>()
        });
        for (key, material) in materials {
            ids.extend(
                material
                    .sense
                    .relations
                    .iter()
                    .filter_map(|r| r.target_word_id),
            );
            if focus.as_ref().is_none_or(|keys| keys.contains(key)) {
                glosses.extend(material.clues.iter().map(|c| key_v1(&c.text)));
            }
        }
        if focus.is_none() {
            glosses.extend(custom.iter().map(|c| key_v1(&c.prompt.definition)));
        }
        let publications = materials
            .values()
            .map(|m| m.publication)
            .collect::<BTreeSet<_>>();
        let mut equivalents =
            source::sense_equivalents(tx, &publications.iter().copied().collect::<Vec<_>>())
                .await?;
        if let Some(keys) = &focus {
            for key in keys {
                if let Some(material) = materials.get(key)
                    && let Some(terms) = equivalents.get(&(material.publication, material.sense.id))
                {
                    glosses.extend(terms.iter().map(|s| key_v1(s)));
                }
            }
        } else {
            glosses.extend(equivalents.values().flatten().map(|s| key_v1(s)));
        }
        let glosses: Vec<_> = glosses.into_iter().collect();
        // Competitors can live outside the learner's lists and above their level.
        // This index holds definitions from every known sense, plus equivalent terms.
        let indexed: Vec<(Uuid, String, String, Vec<String>)> = sqlx::query_as(
            "SELECT DISTINCT c.entry_id,c.spelling,c.part_of_speech,c.definition_keys
             FROM learning_source.next_choice_candidates c JOIN learning_source.next_entries e
             ON e.id=c.entry_id AND e.current_publication_id=c.publication_id
             WHERE c.answer_profile=$1 AND
                 learning_source.structured_gloss_fragments(c.definition_keys) &&
                 learning_source.structured_gloss_fragments($2)",
        )
        .bind(&ctx.english_variant)
        .bind(&glosses)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let mut indexed = indexed;
        let needle = GlossLookup::new(&glosses);
        indexed.retain(|row| row.3.iter().any(|g| needle.overlaps(g)));
        ids.extend(indexed.iter().map(|r| r.0));
        let targets = if multi {
            materials
                .values()
                .filter(|m| m.clues.iter().any(|c| c.structure.is_some()))
                .map(|m| m.entry)
                .collect()
        } else {
            HashSet::new()
        };
        let mut rows = Vec::new();
        let mut positives = HashMap::new();
        let mut higher_senses = HashSet::new();
        let target_ids: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| targets.contains(id))
            .collect();
        for chunk in target_ids.chunks(64) {
            let projected =
                source::catalogue_candidates(tx, chunk, &ctx.english_variant, &targets).await?;
            higher_senses.extend(projected.higher_senses);
            rows.extend(projected.regular);
            positives.extend(projected.structured_positives);
        }
        let mut positive_semantics = CandidateSemantics::default();
        if !private && !targets.is_empty() {
            // The normal choice index excludes context-dependent senses. Use the explicitly
            // bound positive forms to seed recall when a spelling is absent from that index.
            let extra = unindexed_recall_seeds(
                tx,
                &rows,
                positives.values(),
                &ctx.cefr_level,
                &mut positive_semantics,
            )
            .await?;
            let supplement: Vec<Uuid> = sqlx::query_scalar(include_str!("recall.sql"))
                .bind(&target_ids)
                .bind(&ctx.english_variant)
                .bind(&ctx.cefr_level)
                .bind(sqlx::types::Json(extra))
                .fetch_all(&mut **tx)
                .await
                .map_err(AppError::internal)?;
            ids.extend(supplement);
        }
        let remaining: Vec<_> = ids.into_iter().filter(|id| !targets.contains(id)).collect();
        for chunk in remaining.chunks(64) {
            let projected =
                source::catalogue_candidates(tx, chunk, &ctx.english_variant, &targets).await?;
            higher_senses.extend(projected.higher_senses);
            rows.extend(projected.regular);
        }
        let outside: Vec<_> = rows
            .iter()
            .map(|r| r.source.publication_id)
            .filter(|id| !publications.contains(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !outside.is_empty() {
            equivalents.extend(source::sense_equivalents(tx, &outside).await?);
        }
        rows.sort_by(|a, b| a.candidate_ref.cmp(&b.candidate_ref));
        // Keep all paraphrases of a rival sense together: intersecting two hints
        // must not eliminate a legitimate rival simply because each hit a different row.
        let mut rivals = HashMap::<(Uuid, Uuid, Uuid, String), Rival>::new();
        let mut graded = HashSet::new();
        for r in &rows {
            let sub = materials
                .get(&(r.source.entry_id, r.source.pos_id, r.source.sense_id))
                .map(|m| m.sense.sub_pos.clone());
            let key = key_v1(&r.spelling);
            rivals
                .entry((
                    r.source.entry_id,
                    r.source.publication_id,
                    r.source.sense_id,
                    key.clone(),
                ))
                .or_insert_with(|| Rival {
                    keys: vec![key],
                    pos: r.part_of_speech.clone(),
                    sub_pos: sub,
                    glosses: vec![],
                    equivalents: vec![],
                })
                .glosses
                .push(r.definition.clone());
            graded.insert((r.source.entry_id, key_v1(&r.definition)));
        }
        for ((entry, publication, sense, _), rival) in &mut rivals {
            if let Some(terms) = equivalents.get(&(*publication, *sense)) {
                rival.equivalents.clone_from(terms);
                graded.extend(terms.iter().map(|t| (*entry, key_v1(t))));
            }
        }
        let mut spelling: Vec<_> = rivals.into_values().collect();
        // Include whole-word equivalent terms absent from the gradeable sense rows
        // as conservative unknown-POS rivals.
        for (entry, term, _, all) in indexed {
            let missing: Vec<_> = all
                .into_iter()
                .filter(|g| !graded.contains(&(entry, g.to_owned())))
                .collect();
            if !missing.is_empty() {
                spelling.push(Rival {
                    keys: vec![key_v1(&term)],
                    pos: String::new(),
                    sub_pos: None,
                    glosses: vec![],
                    equivalents: missing,
                });
            }
        }
        for c in custom {
            spelling.push(Rival {
                keys: c.answer.keys.clone(),
                pos: String::new(),
                sub_pos: None,
                glosses: vec![c.prompt.definition.clone()],
                equivalents: vec![],
            });
        }
        let names: Vec<(String, String)> = sqlx::query_as(
            "SELECT code,name_zh FROM catalog.sub_parts_of_speech WHERE code=ANY($1)",
        )
        .bind(
            materials
                .values()
                .map(|m| &m.sense.sub_pos)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>(),
        )
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let sub_pos_names: HashMap<_, _> = names.into_iter().collect();
        for rival in &mut spelling {
            rival.sub_pos = rival
                .sub_pos
                .as_ref()
                .and_then(|code| sub_pos_names.get(code))
                .cloned();
        }
        // Higher senses still disambiguate spelling, but must not become visible choices.
        if ctx.cefr_level == "Pre-A1" {
            rows.retain(|r| !higher_senses.contains(&r.source.sense_id));
            positives.retain(|_, r| !higher_senses.contains(&r.source.sense_id));
        }
        let reviews = if multi && !private {
            review::cached(
                tx,
                &publications.iter().copied().collect::<Vec<_>>(),
                &ctx.english_variant,
                &ctx.cefr_level,
                &evidence_revision,
            )
            .await?
        } else {
            HashMap::new()
        };
        Ok(Self {
            private,
            reviews,
            contrast,
            evidence_revision,
            rows,
            positives,
            local,
            custom_spelling: (!custom.is_empty()).then(|| SpellingIndex::new(&spelling)),
            spelling,
            sub_pos_names,
            equivalents,
            thematic_recall: HashMap::new(),
            positive_semantics,
            distractor_semantics: CandidateSemantics::default(),
            synonyms: HashMap::new(),
        })
    }

    /// Choose the shortest single unambiguous clue. If necessary intersect up to three
    /// approved clues of the same sense; every displayed clue applies to the frozen answer.
    pub(super) fn spelling(
        &self,
        c: &Candidate,
        m: Option<&Material<'_>>,
        selected: Option<&[Uuid]>,
    ) -> Option<(String, Option<Uuid>)> {
        if m.is_some_and(|m| m.sense.depends_on_context) {
            return None;
        }
        if m.is_some_and(|m| {
            m.sense
                .relations
                .iter()
                .filter(|r| r.relation == "synonym")
                .any(|r| {
                    r.target_word_id.is_some_and(|id| id != m.entry)
                        || r.pending_target_headword
                            .as_deref()
                            .or(r.target_headword.as_deref())
                            .is_some_and(|s| !c.answer.keys.contains(&key_v1(s)))
                })
        }) {
            return None;
        }
        if m.is_none()
            && c.custom_item_id.is_some()
            && c.prompt.part_of_speech.is_empty()
            && let Some(index) = &self.custom_spelling
        {
            return index.custom_clue(&c.prompt.definition, &c.answer.keys);
        }
        let choices: Vec<_> = match m {
            Some(m) => m
                .clues
                .iter()
                .filter(|cl| selected.is_none_or(|ids| ids.contains(&cl.id)))
                .filter(|cl| !c.answer.keys.iter().any(|k| leaks(&cl.text, k)))
                .map(|cl| (cl.text.as_str(), Some(cl.id)))
                .collect(),
            None => vec![(c.prompt.definition.as_str(), None)],
        };
        let rivals: Vec<_> = self
            .spelling
            .iter()
            .filter(|r| {
                compatible_spelling_pos(&r.pos, &c.prompt.part_of_speech)
                    && !r.keys.iter().all(|k| c.answer.keys.contains(k))
            })
            .collect();
        choose_clues(
            &choices,
            m.and_then(|m| self.equivalents.get(&(m.publication, m.sense.id)))
                .map_or(&[], Vec::as_slice),
            &rivals,
            m.and_then(|m| self.sub_pos_names.get(&m.sense.sub_pos).map(String::as_str)),
        )
    }

    pub(super) async fn thematic_candidates(
        &mut self,
        tx: &mut Tx<'_>,
        positives: &[QuestionCandidate],
        level: &str,
    ) -> Result<Vec<QuestionCandidate>, AppError> {
        // The local list is already the entire approved candidate set.
        if self.private {
            return Ok(Vec::new());
        }
        let mut canonical: Vec<_> = positives.iter().collect();
        canonical.sort_unstable_by_key(|row| {
            (
                row.source.sense_id,
                row.source.definition_id,
                row.source.form_id,
            )
        });
        let sources: Vec<_> = canonical.iter().map(|row| row.source.clone()).collect();
        if let Some(cached) = self.thematic_recall.get(&sources) {
            return Ok(cached.clone());
        }
        let groups: Vec<_> = canonical
            .iter()
            .map(|row| {
                let definition: String = row.definition.chars().take(120).collect();
                std::iter::once((String::new(), definition))
                    .chain(
                        self.terms(row)
                            .iter()
                            .take(7)
                            .map(|term| (String::new(), term.clone())),
                    )
                    .collect()
            })
            .collect();
        let first = &positives[0];
        let mut rows = review_evidence::recall_candidates(
            tx,
            &first.answer_profile,
            level,
            &first.part_of_speech,
            first.source.entry_id,
            &groups,
        )
        .await?;
        let mut seen: HashSet<_> = rows.iter().map(|row| row.source.clone()).collect();
        rows.extend(
            self.formal_topic_candidates(tx, &canonical, level)
                .await?
                .into_iter()
                .filter(|row| seen.insert(row.source.clone())),
        );
        let publications: Vec<_> = rows
            .iter()
            .map(|row| row.source.publication_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.equivalents
            .extend(source::sense_equivalents(tx, &publications).await?);
        self.thematic_recall.insert(sources, rows.clone());
        Ok(rows)
    }

    async fn formal_topic_candidates(
        &mut self,
        tx: &mut Tx<'_>,
        positives: &[&QuestionCandidate],
        level: &str,
    ) -> Result<Vec<QuestionCandidate>, AppError> {
        let target = positives[0];
        let topics: BTreeSet<_> = positives
            .iter()
            .filter_map(|row| {
                self.contrast.align(
                    row,
                    &self.positive_semantics.evidence[&row.accepted_spellings],
                    self.terms(row),
                )
            })
            .flat_map(|reading| {
                reading
                    .recall_topics()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        if topics.is_empty() {
            return Ok(Vec::new());
        }
        let indexed_topics: Vec<_> = topics.iter().collect();
        let preferred: Vec<_> = topics.iter().filter(|key| key.starts_with("wn:")).collect();
        let known: Vec<_> = self
            .rows
            .iter()
            .filter(|row| row.part_of_speech == target.part_of_speech)
            .map(|row| row.source.entry_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let ids: Vec<Uuid> = sqlx::query_scalar(include_str!("topic_recall.sql"))
            .bind(&target.part_of_speech)
            .bind(indexed_topics)
            .bind(preferred)
            .bind(&target.answer_profile)
            .bind(level)
            .bind(target.source.entry_id)
            .bind(known)
            .bind((review_evidence::CANDIDATE_LIMIT * 2) as i64)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut rows = source::candidates(tx, &ids, level, &target.answer_profile).await?;
        rows.retain(|row| row.part_of_speech == target.part_of_speech);
        let publications: Vec<_> = rows
            .iter()
            .map(|row| row.source.publication_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.equivalents
            .extend(source::sense_equivalents(tx, &publications).await?);
        self.prepare_evidence(tx, &rows, false).await?;
        self.contrast.prepare(tx, &rows).await?;
        rows.retain(|row| {
            self.contrast
                .align(
                    row,
                    &self.distractor_semantics.evidence[&row.accepted_spellings],
                    self.terms(row),
                )
                .is_some_and(|reading| reading.recall_topics().any(|key| topics.contains(key)))
        });
        let rank: HashMap<_, _> = ids.into_iter().enumerate().map(|(i, id)| (id, i)).collect();
        rows.sort_by(|a, b| {
            (rank[&a.source.entry_id], &a.candidate_ref)
                .cmp(&(rank[&b.source.entry_id], &b.candidate_ref))
        });
        rows.truncate(review_evidence::CANDIDATE_LIMIT);
        Ok(rows)
    }

    pub(super) async fn reviewed_candidates(
        &mut self,
        tx: &mut Tx<'_>,
        approved: &HashSet<QuestionSource>,
        level: &str,
        profile: &str,
    ) -> Result<Vec<QuestionCandidate>, AppError> {
        let ids: Vec<_> = approved
            .iter()
            .map(|row| row.entry_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let rows: Vec<_> = source::candidates(tx, &ids, level, profile)
            .await?
            .into_iter()
            .filter(|row| approved.contains(&row.source))
            .collect();
        let publications: Vec<_> = rows
            .iter()
            .map(|row| row.source.publication_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.equivalents
            .extend(source::sense_equivalents(tx, &publications).await?);
        Ok(rows)
    }

    pub(super) async fn prepare_evidence(
        &mut self,
        tx: &mut Tx<'_>,
        rows: &[QuestionCandidate],
        positive: bool,
    ) -> Result<(), AppError> {
        let semantics = if positive {
            &mut self.positive_semantics
        } else {
            &mut self.distractor_semantics
        };
        // Replacement searches may consider hundreds of options. Bound
        // document and dictionary reads, keeping each alias group intact.
        let missing: BTreeSet<_> = rows
            .iter()
            .map(|r| r.source.entry_id)
            .filter(|id| !self.synonyms.contains_key(id))
            .collect();
        let ids: Vec<_> = missing.into_iter().collect();
        for chunk in ids.chunks(64) {
            let docs = crate::lexicon::published::read_learning_in(tx, chunk).await?;
            for id in chunk {
                self.synonyms
                    .insert(*id, source::published_synonyms(docs.get(id))?);
            }
        }
        for chunk in rows.chunks(64) {
            let groups = chunk
                .iter()
                .filter(|r| !semantics.evidence.contains_key(&r.accepted_spellings))
                .map(|r| r.accepted_spellings.clone())
                .collect();
            semantics
                .evidence
                .extend(Evidence::structured_groups(tx, groups, positive).await?);
        }
        for r in rows {
            if !semantics.contexts.contains_key(&r.candidate_ref) {
                let terms: &[String] = self
                    .equivalents
                    .get(&(r.source.publication_id, r.source.sense_id))
                    .map_or(&[], Vec::as_slice);
                let mapped = semantics.evidence[&r.accepted_spellings].sense_context(r, terms);
                semantics.contexts.insert(r.candidate_ref.clone(), mapped);
            }
        }
        Ok(())
    }

    pub(super) fn terms(&self, r: &QuestionCandidate) -> &[String] {
        self.equivalents
            .get(&(r.source.publication_id, r.source.sense_id))
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn equivalent_labels(&self, a: &QuestionCandidate, b: &QuestionCandidate) -> bool {
        let a_terms = self.terms(a);
        let b_terms = self.terms(b);
        a_terms.iter().any(|term| {
            meanings_overlap(term, &b.definition)
                || b_terms.iter().any(|other| meanings_overlap(term, other))
        }) || b_terms
            .iter()
            .any(|term| meanings_overlap(term, &a.definition))
    }

    pub(super) fn synonyms(&self, a: &QuestionCandidate, b: &QuestionCandidate) -> bool {
        [(a, b), (b, a)].iter().any(|(first, second)| {
            self.synonyms
                .get(&first.source.entry_id)
                .is_some_and(|(ids, keys)| {
                    ids.contains(&second.source.entry_id)
                        || second
                            .accepted_spellings
                            .iter()
                            .any(|s| keys.contains(&key_v1(s)))
                })
        })
    }
}

// A noun phrase can answer a noun cue (e.g. pollen / pollen grain).
// A private custom word without a POS also remains a possible rival.
fn compatible_spelling_pos(a: &str, b: &str) -> bool {
    a.is_empty()
        || b.is_empty()
        || a.strip_prefix("phrase_").unwrap_or(a) == b.strip_prefix("phrase_").unwrap_or(b)
}

fn choose_clues(
    clues: &[(&str, Option<Uuid>)],
    equivalents: &[String],
    rivals: &[&Rival],
    sub: Option<&str>,
) -> Option<(String, Option<Uuid>)> {
    let mut remaining = rivals.to_vec();
    let mut used = Vec::<&str>::new();
    let mut first_id = None;
    for _ in 0..3 {
        let (clue, id, survivors) = clues
            .iter()
            .filter(|(s, _)| !used.contains(s))
            .map(|(s, id)| {
                let left: Vec<_> = remaining
                    .iter()
                    .copied()
                    .filter(|r| {
                        r.glosses
                            .iter()
                            .chain(&r.equivalents)
                            .any(|g| meanings_overlap(s, g))
                            || equivalents.iter().any(|term| {
                                r.equivalents
                                    .iter()
                                    .chain(&r.glosses)
                                    .any(|g| meanings_overlap(term, g))
                            })
                    })
                    .collect();
                (*s, *id, left)
            })
            .min_by_key(|(s, _, left)| (left.len(), s.chars().count()))?;
        if used.is_empty() {
            first_id = id;
        } else if survivors.len() == remaining.len() {
            return None;
        }
        used.push(clue);
        if survivors.is_empty() {
            return Some((used.join("；"), first_id));
        }
        if let Some(name) = sub
            && !name.trim().is_empty()
            && survivors.iter().all(|r| {
                r.sub_pos
                    .as_deref()
                    .is_some_and(|v| !v.is_empty() && v != name)
            })
        {
            return Some((format!("{}（{}）", used.join("；"), name), first_id));
        }
        remaining = survivors;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cross_list_recall_filters_shared_fragments_and_preserves_gloss_alternatives() {
        let lookup = GlossLookup::new(&["花粉；雄性花粉粒".into(), "籽".into()]);
        assert!(lookup.overlaps("花粉粒"));
        assert!(lookup.overlaps("植物的籽；籽"));
        assert!(!lookup.overlaps("雄性器官"));
        assert!(!lookup.overlaps("籽粒"));
    }

    #[test]
    fn custom_spelling_index_matches_single_clue_selection() {
        let rivals = [
            Rival {
                keys: vec!["seed".into()],
                pos: String::new(),
                sub_pos: None,
                glosses: vec!["籽；花粉的".into()],
                equivalents: vec![],
            },
            Rival {
                keys: vec!["other".into(), "alias".into()],
                pos: "noun".into(),
                sub_pos: Some("可数名词".into()),
                glosses: vec!["多种、释义；花粉".into()],
                equivalents: vec!["雄性花粉粒".into(), "ＡＢＣ".into()],
            },
        ];
        let index = SpellingIndex::new(&rivals);
        for keys in [
            vec!["seed"],
            vec!["other"],
            vec!["other", "alias"],
            vec!["unknown"],
        ] {
            let keys: Vec<String> = keys.into_iter().map(String::from).collect();
            let eligible: Vec<_> = rivals
                .iter()
                .filter(|r| !r.keys.iter().all(|k| keys.contains(k)))
                .collect();
            for text in [
                "籽",
                "籽粒",
                "花粉",
                "花粉粒",
                "花粉的",
                "雄性器官",
                "释义",
                "ABC",
                "abcde",
                "不同/多种",
                "；",
            ] {
                let expected = choose_clues(&[(text, None)], &[], &eligible, None);
                assert_eq!(index.custom_clue(text, &keys), expected, "{text} {keys:?}");
            }
        }
    }

    #[test]
    fn ambiguous_clue_needs_an_actual_distinction() {
        assert!(compatible_spelling_pos("noun", "phrase_noun"));
        assert!(!compatible_spelling_pos("noun", "phrase_verb"));
        let rival = Rival {
            keys: vec![],
            pos: "noun".into(),
            sub_pos: Some("可数名词".into()),
            glosses: vec!["花粉".into()],
            equivalents: vec![],
        };
        let rivals = [&rival];
        let hints = [("花粉", None)];
        assert!(choose_clues(&hints, &[], &rivals, None).is_none());
        assert_eq!(
            choose_clues(&hints, &[], &rivals, Some("不可数名词"))
                .unwrap()
                .0,
            "花粉（不可数名词）"
        );
        assert_eq!(
            choose_clues(
                &[
                    ("花粉", None),
                    ("花粉的总称", None),
                    ("雄蕊产生的细小颗粒的统称", None)
                ],
                &[],
                &rivals,
                None
            )
            .unwrap()
            .0,
            "雄蕊产生的细小颗粒的统称"
        );
    }
}
