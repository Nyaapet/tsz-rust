//! Recall only reviewed publications. Private custom items join spelling comparisons within this task.
use super::*;
use crate::question_bank::{
    dto::QuestionCandidate,
    semantics::{Context, Evidence},
    source,
};
use std::collections::HashSet;

pub(super) struct Catalogue {
    pub rows: Vec<QuestionCandidate>,
    pub local: HashSet<Uuid>,
    pub evidence: HashMap<Vec<String>, Evidence>,
    equivalents: HashMap<(Uuid, Uuid), Vec<String>>,
    pub contexts: HashMap<String, Option<Context>>,
    synonyms: HashMap<Uuid, (HashSet<Uuid>, HashSet<String>)>,
    spelling: Vec<Rival>,
    sub_pos_names: HashMap<String, String>,
}
struct Rival {
    keys: Vec<String>,
    pos: String,
    sub_pos: Option<String>,
    glosses: Vec<String>,
    equivalents: Vec<String>,
}

/// The immutable native publication preserves the original sense owner and locale.
async fn sense_equivalents(
    tx: &mut Tx<'_>,
    publications: &[Uuid],
) -> Result<HashMap<(Uuid, Uuid), Vec<String>>, AppError> {
    let rows:Vec<(Uuid,Uuid,String)>=sqlx::query_as(
        "SELECT p.id,(s->>'id')::uuid,t->>'text' FROM lexicon_next.publications p
         JOIN learning_source.next_entries eligible ON eligible.current_publication_id=p.id AND eligible.id=p.entry_id
         JOIN lexicon_next.entries e ON e.id=p.entry_id
         CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{draft,senses}') s
         CROSS JOIN LATERAL jsonb_array_elements(s->'equivalents') t
         WHERE p.id=ANY($1) AND t->>'locale'=e.medium_locale AND t->>'text' IS NOT NULL
         ORDER BY p.id,s->>'id',t->>'text'"
    ).bind(publications).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let mut result = HashMap::<_, Vec<_>>::new();
    for (publication, sense, text) in rows {
        if chinese_prompt(&text) {
            result.entry((publication, sense)).or_default().push(text);
        }
    }
    Ok(result)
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
        let local: HashSet<Uuid> = materials.keys().map(|k| k.0).collect();
        let mut ids: BTreeSet<Uuid> = local.iter().copied().collect();
        let mut glosses = BTreeSet::new();

        for material in materials.values() {
            ids.extend(
                material
                    .sense
                    .relations
                    .iter()
                    .filter_map(|r| r.target_word_id),
            );
            glosses.extend(material.clues.iter().map(|c| key_v1(&c.text)));
        }
        glosses.extend(custom.iter().map(|c| key_v1(&c.prompt.definition)));
        let publications = materials
            .values()
            .map(|m| m.publication)
            .collect::<BTreeSet<_>>();
        let mut equivalents =
            sense_equivalents(tx, &publications.iter().copied().collect::<Vec<_>>()).await?;
        glosses.extend(equivalents.values().flatten().map(|s| key_v1(s)));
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
        if multi {
            let targets: Vec<_> = materials
                .values()
                .filter(|m| m.clues.iter().any(|c| c.structure.is_some()))
                .map(|m| m.entry)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let supplement: Vec<Uuid> = sqlx::query_scalar(include_str!("recall.sql"))
                .bind(targets)
                .bind(&ctx.english_variant)
                .bind(&ctx.cefr_level)
                .fetch_all(&mut **tx)
                .await
                .map_err(AppError::internal)?;
            ids.extend(supplement);
        }
        let mut rows = Vec::new();
        for chunk in ids.into_iter().collect::<Vec<_>>().chunks(64) {
            rows.extend(source::candidates(tx, chunk, "C2", &ctx.english_variant).await?);
        }
        let outside: Vec<_> = rows
            .iter()
            .map(|r| r.source.publication_id)
            .filter(|id| !publications.contains(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !outside.is_empty() {
            equivalents.extend(sense_equivalents(tx, &outside).await?);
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
        Ok(Self {
            rows,
            local,
            spelling,
            sub_pos_names,
            equivalents,
            contexts: HashMap::new(),
            evidence: HashMap::new(),
            synonyms: HashMap::new(),
        })
    }

    /// Choose the shortest single unambiguous clue. If necessary intersect up to three
    /// approved clues of the same sense; every displayed clue applies to the frozen answer.
    pub(super) fn spelling(
        &self,
        c: &Candidate,
        m: Option<&Material<'_>>,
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
        let choices: Vec<_> = match m {
            Some(m) => m
                .clues
                .iter()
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

    pub(super) async fn prepare_evidence(
        &mut self,
        tx: &mut Tx<'_>,
        rows: &[QuestionCandidate],
    ) -> Result<(), AppError> {
        for r in rows {
            if !self.evidence.contains_key(&r.accepted_spellings) {
                self.evidence.insert(
                    r.accepted_spellings.clone(),
                    Evidence::load(tx, &r.accepted_spellings).await?,
                );
            }
            if !self.contexts.contains_key(&r.candidate_ref) {
                let mapped = self.evidence[&r.accepted_spellings].sense_context(r, self.terms(r));
                self.contexts.insert(r.candidate_ref.clone(), mapped);
            }
            if let std::collections::hash_map::Entry::Vacant(slot) =
                self.synonyms.entry(r.source.entry_id)
            {
                slot.insert(source::synonym_refs(tx, r.source.entry_id).await?);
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
