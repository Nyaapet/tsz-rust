//! Pure selection rules over the published candidate index; never writes a question bank.
use super::{
    dto::*,
    semantics::{self, Evidence},
    source,
};
use crate::{error::AppError, learning_tasks::repository::Tx, platform::text::key_v1};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
type Quality = (u16, Reverse<usize>, Reverse<usize>);
use uuid::Uuid;

mod catalogue;

const PAGE_SIZE: usize = 64;
#[derive(Default)]
struct Features {
    spelling_key: String,
}
#[derive(sqlx::FromRow)]
struct IndexedCandidate {
    entry_id: Uuid,
    publication_id: Uuid,
    pos_id: Uuid,
    sense_id: Uuid,
    definition_id: Uuid,
    form_id: Uuid,
    spelling: String,
    accepted_keys: Vec<String>,
    definition_keys: Vec<String>,
    level: String,
    #[sqlx(skip)]
    features: Features,
}
#[derive(Default)]
struct PageCache {
    rows: Vec<Arc<IndexedCandidate>>,
    after: Option<[Uuid; 5]>,
    exhausted: bool,
}
#[derive(Clone, Hash, Eq, PartialEq)]
struct Recall {
    pos: String,
    domains: Vec<String>,
    related: Vec<String>,
    definition: String,
}
// Cache only inside a pool. Pre-A1 also checks the parent sense, which the
// definition-level index cannot represent. Other levels keep full projection.
struct Distractor {
    keys: HashSet<String>,
    spelling: String,
    evidence: Arc<Evidence>,
    context: Option<semantics::Context>,
}

fn aliases(row: &QuestionCandidate) -> Vec<String> {
    row.accepted_spellings.iter().map(|s| key_v1(s)).collect()
}

pub struct Pool {
    snapshot: bool,
    public_index: bool,
    pub supplemental_entries: Vec<Uuid>,
    pub failure_reason: Option<&'static str>,
    pages: HashMap<Recall, PageCache>,
    catalogue: Option<catalogue::Catalogue>,
    evidence: HashMap<Vec<String>, Arc<Evidence>>,
    incoming: HashMap<String, HashMap<String, Vec<String>>>,
    distractors: HashMap<QuestionSource, Distractor>,
    glosses: semantics::GlossCache,
    current: HashMap<Uuid, Vec<QuestionCandidate>>,
    synonyms: HashMap<Uuid, (HashSet<Uuid>, HashSet<String>)>,
    equivalents: HashMap<(Uuid, Uuid), Vec<String>>,
    equivalent_publications: HashSet<Uuid>,
    level: String,
    profile: String,
}
impl Pool {
    pub async fn load(tx: &mut Tx<'_>, level: &str, profile: &str) -> Result<Self, AppError> {
        source::validate_context(level, profile)?;
        let _: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM dictionary.datasets WHERE status='active' ORDER BY id FOR SHARE",
        )
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let public_index: bool = sqlx::query_scalar(
            "SELECT nullif(current_setting('tsz.practice_run',true),'') IS NULL",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        Ok(Self::new(level, profile, false, public_index))
    }

    pub(super) fn snapshot(level: &str, profile: &str) -> Result<Self, AppError> {
        source::validate_context(level, profile)?;
        Ok(Self::new(level, profile, true, true))
    }

    fn new(level: &str, profile: &str, snapshot: bool, public_index: bool) -> Self {
        Self {
            snapshot,
            public_index,
            supplemental_entries: vec![],
            failure_reason: None,
            pages: HashMap::new(),
            catalogue: None,
            evidence: HashMap::new(),
            incoming: HashMap::new(),
            distractors: HashMap::new(),
            glosses: Default::default(),
            current: HashMap::new(),
            synonyms: HashMap::new(),
            equivalents: HashMap::new(),
            equivalent_publications: HashSet::new(),
            level: level.into(),
            profile: profile.into(),
        }
    }
    pub(crate) async fn load_equivalents(
        &mut self,
        tx: &mut Tx<'_>,
        publications: impl IntoIterator<Item = Uuid>,
    ) -> Result<(), AppError> {
        let missing: HashSet<_> = publications
            .into_iter()
            .filter(|id| !self.equivalent_publications.contains(id))
            .collect();
        let missing: Vec<_> = missing.into_iter().collect();
        for chunk in missing.chunks(PAGE_SIZE) {
            self.equivalents
                .extend(source::sense_equivalents(tx, chunk).await?);
            self.equivalent_publications.extend(chunk.iter().copied());
        }
        Ok(())
    }
    // Limit each prefetch to one page and keep each target's exact alias
    // set. An incoming antonym applies only to the matching POS and spelling.
    pub(super) async fn prepare_targets(
        &mut self,
        tx: &mut Tx<'_>,
        targets: &[&QuestionCandidate],
    ) -> Result<(), AppError> {
        if self.public_index && targets.len() >= PAGE_SIZE {
            self.catalogue = catalogue::Catalogue::load(tx, &self.level, &self.profile).await?;
        }
        for page in targets.chunks(PAGE_SIZE) {
            let ids: Vec<_> = page
                .iter()
                .map(|t| t.source.entry_id)
                .filter(|id| !self.synonyms.contains_key(id))
                .collect();
            if !ids.is_empty() {
                let docs = if self.snapshot {
                    crate::lexicon::published::read_learning_snapshot(tx, &ids).await?
                } else {
                    crate::lexicon::published::read_learning_in(tx, &ids).await?
                };
                for id in ids {
                    self.synonyms
                        .insert(id, source::published_synonyms(docs.get(&id))?);
                }
            }
            let groups = page.iter().map(|t| t.accepted_spellings.clone()).collect();
            for (spellings, evidence) in
                Evidence::load_bank_groups(tx, groups, self.snapshot).await?
            {
                self.evidence
                    .insert(spellings.iter().map(|s| key_v1(s)).collect(), evidence);
            }
            let mut by_pos = std::collections::BTreeMap::<&str, HashSet<String>>::new();
            for t in page {
                let keys = by_pos.entry(&t.part_of_speech).or_default();
                keys.extend(aliases(t));
                keys.insert(key_v1(&t.spelling));
            }
            for (pos, keys) in by_pos {
                let known = self.incoming.entry(pos.to_owned()).or_default();
                let missing: Vec<_> = keys
                    .into_iter()
                    .filter(|k| !known.contains_key(k))
                    .collect();
                if missing.is_empty() {
                    continue;
                }
                let rows: Vec<(String, String)> = sqlx::query_as(
                    "SELECT DISTINCT a.term, sem.normalized_term
                     FROM dictionary.choice_semantics sem JOIN dictionary.datasets d ON d.id=sem.dataset_id
                     CROSS JOIN LATERAL unnest(sem.antonyms) a(term)
                     WHERE d.status='active' AND sem.pos=$1 AND sem.antonyms && $2::text[] AND a.term=ANY($2)"
                )
                .bind(pos)
                .bind(&missing)
                .fetch_all(&mut **tx)
                .await
                .map_err(AppError::internal)?;
                for key in missing {
                    known.insert(key, Vec::new());
                }
                for (alias, word) in rows {
                    known.entry(alias).or_default().push(word);
                }
            }
        }
        Ok(())
    }

    async fn load_next(&mut self, tx: &mut Tx<'_>, key: &Recall) -> Result<(), AppError> {
        if let Some(catalogue) = &self.catalogue {
            catalogue.extend(key, self.pages.entry(key.clone()).or_default());
            return Ok(());
        }
        let after = self.pages.get(key).and_then(|p| p.after);
        let mut query = sqlx::QueryBuilder::new(
            "SELECT c.entry_id,c.publication_id,c.pos_id,c.sense_id,c.definition_id,c.form_id,
                    c.spelling,c.accepted_keys,c.definition_keys,c.level FROM ",
        );
        if self.public_index {
            // The old UNION view excludes legacy rows via identities.next_id.
            // Keep the ordered index as the outer scan. OFFSET 0 prevents the
            // planner from expanding every publication before applying LIMIT.
            query.push("learning_source.next_choice_candidates c
              WHERE nullif(current_setting('tsz.practice_run',true),'') IS NULL
                AND EXISTS (SELECT FROM learning_source.next_entries n
                     WHERE n.id=c.entry_id AND n.current_publication_id=c.publication_id
                       AND n.archived_at IS NULL AND n.teaching_eligible OFFSET 0)
                AND EXISTS (SELECT FROM learning_source.identities i WHERE i.next_id=c.entry_id OFFSET 0)");
        } else {
            query.push("private_practice.choice_candidates c WHERE c.archived_at IS NULL
               AND c.teaching_eligible AND EXISTS (SELECT FROM learning_source.identities i WHERE i.next_id=c.entry_id)");
        }
        query.push(" AND c.answer_profile=");
        query
            .push_bind(&self.profile)
            .push(" AND c.level=ANY(public.cefr_levels_through(")
            .push_bind(&self.level)
            .push(")) AND c.part_of_speech=")
            .push_bind(&key.pos);
        query
            .push(" AND NOT (")
            .push_bind(&key.definition)
            .push("=ANY(c.definition_keys))");
        if let Some(cursor) = after {
            query.push(" AND (c.entry_id,c.pos_id,c.sense_id,c.definition_id,c.form_id)>(");
            let mut values = query.separated(",");
            for value in cursor {
                values.push_bind(value);
            }
            query.push(")");
        }
        if !key.related.is_empty() {
            query
                .push(" AND lexicon.question_candidate_key_v1(c.spelling)=ANY(")
                .push_bind(&key.related)
                .push("::text[])");
        } else if !key.domains.is_empty() {
            query.push(" AND (nullif(current_setting('tsz.practice_run',true),'') IS NOT NULL OR EXISTS(SELECT 1 FROM dictionary.choice_semantics sem JOIN dictionary.datasets d ON d.id=sem.dataset_id WHERE d.status='active' AND sem.normalized_term=lexicon.question_candidate_key_v1(c.spelling) AND sem.pos=c.part_of_speech AND sem.domains && ").push_bind(&key.domains).push("::text[] OFFSET 0))");
        }
        query
            .push(" ORDER BY c.entry_id,c.pos_id,c.sense_id,c.definition_id,c.form_id LIMIT ")
            .push_bind(PAGE_SIZE as i64);
        let mut rows: Vec<IndexedCandidate> = query
            .build_query_as()
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        let exhausted = rows.len() < PAGE_SIZE;
        for row in &mut rows {
            row.features = Features {
                spelling_key: key_v1(&row.spelling),
            };
        }
        let page = self.pages.entry(key.clone()).or_default();
        if let Some(last) = rows.last() {
            page.after = Some([
                last.entry_id,
                last.pos_id,
                last.sense_id,
                last.definition_id,
                last.form_id,
            ]);
        }
        page.exhausted = exhausted;
        page.rows.extend(rows.into_iter().map(Arc::new));
        Ok(())
    }
    pub async fn content(
        &mut self,
        tx: &mut Tx<'_>,
        target: &QuestionCandidate,
        level: &str,
        supplement: bool,
        meaning_choice: bool,
    ) -> Result<Option<BankQuestionContent>, AppError> {
        self.content_avoiding(tx, target, level, supplement, meaning_choice, None)
            .await
    }

    /// A new recognition question may exclude one previous distractor. Every replacement
    /// must still pass the normal semantic, publication and distinctness checks.
    pub(crate) async fn content_avoiding(
        &mut self,
        tx: &mut Tx<'_>,
        target: &QuestionCandidate,
        level: &str,
        supplement: bool,
        meaning_choice: bool,
        excluded: Option<Uuid>,
    ) -> Result<Option<BankQuestionContent>, AppError> {
        self.supplemental_entries.clear();
        self.failure_reason = Some("insufficient_distractors");
        if let std::collections::hash_map::Entry::Vacant(e) =
            self.synonyms.entry(target.source.entry_id)
        {
            e.insert(source::synonym_refs(tx, target.source.entry_id).await?);
        }
        let target_key = key_v1(&target.spelling);
        let spelling: Vec<_> = target.spelling.chars().collect();
        let evidence_key = aliases(target);
        if !self.evidence.contains_key(&evidence_key) {
            self.evidence.insert(
                evidence_key.clone(),
                Arc::new(
                    Evidence::bank_evidence(tx, &target.accepted_spellings, self.snapshot).await?,
                ),
            );
        }
        let target_evidence = self.evidence[&evidence_key].clone();
        self.load_equivalents(tx, [target.source.publication_id])
            .await?;
        let target_equivalents = self
            .equivalents
            .get(&(target.source.publication_id, target.source.sense_id))
            .cloned()
            .unwrap_or_default();
        let Some(context) = target_evidence.choice_context(target, &target_equivalents) else {
            self.failure_reason = Some(if target_evidence.complete {
                "target_unaligned"
            } else {
                "evidence_incomplete"
            });
            return Ok(None);
        };
        let mut domains: Vec<_> = context.domains.iter().cloned().collect();
        domains.sort();
        let keys: Vec<_> = target
            .accepted_spellings
            .iter()
            .chain(std::iter::once(&target.spelling))
            .map(|s| key_v1(s))
            .collect();
        let incoming = if let Some(by_alias) = self.incoming.get(&target.part_of_speech)
            && keys.iter().all(|k| by_alias.contains_key(k))
        {
            keys.iter()
                .flat_map(|k| by_alias[k].iter().cloned())
                .collect::<Vec<_>>()
        } else {
            sqlx::query_scalar(
                "SELECT DISTINCT sem.normalized_term FROM dictionary.choice_semantics sem
                 JOIN dictionary.datasets d ON d.id=sem.dataset_id
                 WHERE d.status='active' AND sem.pos=$1 AND sem.antonyms && $2::text[]",
            )
            .bind(&target.part_of_speech)
            .bind(&keys)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?
        };
        let mut related: Vec<_> = context.related.iter().cloned().chain(incoming).collect();
        related.sort();
        related.dedup();
        let mut recalls = Vec::new();
        if !related.is_empty() {
            recalls.push(Recall {
                pos: target.part_of_speech.clone(),
                domains: vec![],
                related,
                definition: key_v1(&target.definition),
            });
        }
        if !domains.is_empty() {
            recalls.push(Recall {
                pos: target.part_of_speech.clone(),
                domains,
                related: vec![],
                definition: key_v1(&target.definition),
            });
        }
        if supplement && supplement_allowed(level, &target.part_of_speech, &self.profile) {
            recalls.push(Recall {
                pos: target.part_of_speech.clone(),
                domains: vec![],
                related: vec![],
                definition: key_v1(&target.definition),
            });
        }
        let spelling_keys: HashSet<_> = keys.into_iter().collect();
        let target_atoms = semantics::atoms(&target.definition);
        let mut entries = HashSet::from([target.source.entry_id]);
        entries.extend(excluded);
        let mut choices: HashMap<Uuid, (Quality, QuestionCandidate)> = HashMap::new();
        // Explicit relations use indexed word lookup; domain pages are shared across targets.
        for key in recalls {
            let supplementary = key.domains.is_empty() && key.related.is_empty();
            if supplementary
                && best_choices(&choices, target, meaning_choice, &self.equivalents).len() == 3
            {
                break;
            }
            let mut start = 0;
            loop {
                if !self.pages.contains_key(&key)
                    || (start == self.pages[&key].rows.len() && !self.pages[&key].exhausted)
                {
                    self.load_next(tx, &key).await?;
                }
                let end = (start + PAGE_SIZE).min(self.pages[&key].rows.len());
                if start == end {
                    break;
                }
                let publication_ids: Vec<_> = self.pages[&key].rows[start..end]
                    .iter()
                    .map(|row| row.publication_id)
                    .collect();
                self.load_equivalents(tx, publication_ids).await?;
                let page = &self.pages[&key];
                let target_synonyms = &self.synonyms[&target.source.entry_id];
                let ranked: Vec<_> = page.rows[start..end]
                    .iter()
                    .filter(|r| {
                        !r.spelling.trim().is_empty()
                            && !entries.contains(&r.entry_id)
                            && !target_synonyms.0.contains(&r.entry_id)
                            && !target_synonyms.1.contains(&r.features.spelling_key)
                            && !r.accepted_keys.iter().any(|k| spelling_keys.contains(k))
                            && !r
                                .definition_keys
                                .iter()
                                .any(|d| self.glosses.overlaps(&target.definition, d))
                    })
                    .collect();
                // Resolve the page under the same publication locks, not one
                // query per surviving option. Keep even empty projections.
                let mut missing: Vec<_> = ranked
                    .iter()
                    .map(|r| r.entry_id)
                    .filter(|id| !self.current.contains_key(id))
                    .collect();
                missing.dedup();
                if !missing.is_empty() {
                    let docs = if self.snapshot {
                        crate::lexicon::published::read_learning_snapshot(tx, &missing).await?
                    } else {
                        crate::lexicon::published::read_learning_in(tx, &missing).await?
                    };
                    let mut groups = HashSet::new();
                    for id in missing {
                        let doc = docs.get(&id);
                        let rows = if let Some(p) = doc.filter(|p| {
                            crate::lexicon::published::LearningSourceUse::NewQuestion.accepts(p)
                        }) {
                            source::project_documents(
                                vec![p],
                                if self.level == "Pre-A1" {
                                    &self.level
                                } else {
                                    "C2"
                                },
                                &self.profile,
                                &HashSet::new(),
                            )?
                            .regular
                        } else {
                            Vec::new()
                        };
                        if self.snapshot {
                            for c in &rows {
                                if !self.evidence.contains_key(&aliases(c)) {
                                    groups.insert(c.accepted_spellings.clone());
                                }
                            }
                        }
                        self.current.insert(id, rows);
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            self.synonyms.entry(id)
                        {
                            e.insert(source::published_synonyms(doc)?);
                        }
                    }
                    // Collect supplemental aliases in bounded pages instead
                    // of one evidence round trip per distractor.
                    let groups: Vec<_> = groups.into_iter().collect();
                    for page in groups.chunks(PAGE_SIZE) {
                        for (spellings, evidence) in
                            Evidence::load_bank_groups(tx, page.iter().cloned().collect(), true)
                                .await?
                        {
                            self.evidence
                                .insert(spellings.iter().map(|s| key_v1(s)).collect(), evidence);
                        }
                    }
                }
                for r in ranked {
                    if entries.contains(&r.entry_id) {
                        continue;
                    }
                    if self.synonyms[&r.entry_id]
                        .0
                        .contains(&target.source.entry_id)
                        || self.synonyms[&r.entry_id].1.contains(&target_key)
                    {
                        continue;
                    }
                    let Some(c) = self.current[&r.entry_id].iter().find(|c| {
                        c.source.publication_id == r.publication_id
                            && c.source.pos_id == r.pos_id
                            && c.source.sense_id == r.sense_id
                            && c.source.definition_id == r.definition_id
                            && c.source.form_id == r.form_id
                    }) else {
                        continue;
                    };
                    if c.other_definitions
                        .iter()
                        .chain(std::iter::once(&c.definition))
                        .any(|d| self.glosses.overlaps(&target.definition, d))
                    {
                        continue;
                    }
                    if meaning_choice
                        && target
                            .other_definitions
                            .iter()
                            .any(|d| self.glosses.overlaps(d, &c.definition))
                    {
                        continue;
                    }
                    let candidate_equivalents = self
                        .equivalents
                        .get(&(c.source.publication_id, c.source.sense_id))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let prepared = match self.distractors.entry(c.source.clone()) {
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                        std::collections::hash_map::Entry::Vacant(e) => {
                            let candidate_key = aliases(c);
                            let evidence = match self.evidence.entry(candidate_key.clone()) {
                                std::collections::hash_map::Entry::Occupied(e) => {
                                    Arc::clone(e.get())
                                }
                                std::collections::hash_map::Entry::Vacant(e) => Arc::clone(
                                    e.insert(Arc::new(
                                        Evidence::bank_evidence(
                                            tx,
                                            &c.accepted_spellings,
                                            self.snapshot,
                                        )
                                        .await?,
                                    )),
                                ),
                            };
                            let spelling = key_v1(&c.spelling);
                            e.insert(Distractor {
                                keys: candidate_key
                                    .into_iter()
                                    .chain(std::iter::once(spelling.clone()))
                                    .collect(),
                                spelling,
                                context: evidence.choice_context(c, candidate_equivalents),
                                evidence,
                            })
                        }
                    };
                    let Some(candidate_context) = &prepared.context else {
                        continue;
                    };
                    let evidence = &prepared.evidence;
                    if target_evidence.conflicts_with_keys(
                        evidence,
                        &spelling_keys,
                        &prepared.keys,
                        &target_atoms,
                    ) || self
                        .glosses
                        .conflicts_with_translations(evidence, &target_equivalents)
                        || self
                            .glosses
                            .conflicts_with_translations(&target_evidence, candidate_equivalents)
                        || target_equivalents.iter().any(|term| {
                            c.other_definitions
                                .iter()
                                .chain(std::iter::once(&c.definition))
                                .any(|d| self.glosses.reviewed_overlap(term, d))
                        })
                        || candidate_equivalents.iter().any(|term| {
                            target
                                .other_definitions
                                .iter()
                                .chain(std::iter::once(&target.definition))
                                .any(|d| self.glosses.reviewed_overlap(term, d))
                        })
                    {
                        continue;
                    }
                    let quality = match context.quality_by_key(
                        &target_key,
                        candidate_context,
                        &prepared.spelling,
                    ) {
                        Some(quality) => quality,
                        None if supplementary => 0,
                        None => continue,
                    };
                    let score = (
                        quality,
                        Reverse(level_distance(&target.level, &r.level)),
                        Reverse(
                            spelling
                                .len()
                                .abs_diff(r.features.spelling_key.chars().count()),
                        ),
                    );
                    match choices.entry(r.entry_id) {
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert((score, c.clone()));
                        }
                        std::collections::hash_map::Entry::Occupied(mut e) => {
                            if score > e.get().0 {
                                e.insert((score, c.clone()));
                            }
                        }
                    }
                }
                // A bounded window of distinct entries; continue if spelling aliases still prevent a triple.
                if choices.len() >= 24
                    && best_choices(&choices, target, meaning_choice, &self.equivalents).len() == 3
                {
                    break;
                }
                start = end;
                if start == page.rows.len() && page.exhausted {
                    break;
                }
            }
        }
        let supplemental: HashSet<_> = choices
            .iter()
            .filter(|(_, (score, _))| score.0 == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut choices = best_choices(&choices, target, meaning_choice, &self.equivalents);
        if choices.len() != 3 {
            return Ok(None);
        }
        self.supplemental_entries = choices
            .iter()
            .filter(|c| supplemental.contains(&c.source.entry_id))
            .map(|c| c.source.entry_id)
            .collect();
        self.failure_reason = None;
        choices.insert(0, target.clone());
        let options: Vec<_> = choices
            .into_iter()
            .enumerate()
            .map(|(i, c)| BankQuestionOption {
                option_id: ["A", "B", "C", "D"][i].into(),
                explanation: format!("{}：{}", c.spelling, c.definition),
                candidate: c,
            })
            .collect();
        Ok(Some(BankQuestionContent {
            target: target.clone(),
            prompt: target.definition.clone(),
            question_level: level.into(),
            answer_profile: self.profile.clone(),
            explanation: options
                .iter()
                .map(|o| o.explanation.clone())
                .collect::<Vec<_>>()
                .join("\n"),
            options,
            correct_option_id: "A".into(),
            concerns: vec![],
        }))
    }
}
fn best_choices(
    choices: &HashMap<Uuid, (Quality, QuestionCandidate)>,
    target: &QuestionCandidate,
    meaning_choice: bool,
    equivalents: &HashMap<(Uuid, Uuid), Vec<String>>,
) -> Vec<QuestionCandidate> {
    let mut ranked: Vec<_> = choices.values().collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.source.entry_id.cmp(&b.1.source.entry_id))
    });
    let mut used: HashSet<_> = target
        .accepted_spellings
        .iter()
        .chain(std::iter::once(&target.spelling))
        .map(|s| key_v1(s))
        .collect();
    let mut selected: Vec<QuestionCandidate> = Vec::new();
    for (_, c) in ranked {
        let keys: HashSet<_> = c
            .accepted_spellings
            .iter()
            .chain(std::iter::once(&c.spelling))
            .map(|s| key_v1(s))
            .collect();
        if !keys.is_disjoint(&used)
            || (meaning_choice
                && selected.iter().any(|other| {
                    let a = equivalents
                        .get(&(other.source.publication_id, other.source.sense_id))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let b = equivalents
                        .get(&(c.source.publication_id, c.source.sense_id))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    definitions_overlap(&other.definition, &c.definition)
                        || a.iter().any(|left| {
                            std::iter::once(&c.definition)
                                .chain(b)
                                .any(|right| semantics::reviewed_term_overlaps(left, right))
                        })
                        || b.iter().any(|right| {
                            semantics::reviewed_term_overlaps(right, &other.definition)
                        })
                }))
        {
            continue;
        }
        used.extend(keys);
        selected.push(c.clone());
        if selected.len() == 3 {
            break;
        }
    }
    selected
}
fn level_distance(a: &str, b: &str) -> usize {
    let levels = crate::cefr::LEVELS;
    levels
        .iter()
        .position(|s| *s == a)
        .unwrap_or(0)
        .abs_diff(levels.iter().position(|s| *s == b).unwrap_or(0))
}
pub fn definitions_overlap(a: &str, b: &str) -> bool {
    semantics::meanings_overlap(a, b)
}

/// Versioned retirement boundary. Close a reviewed level/POS/profile cohort here;
/// dictionary size never toggles policy automatically. See tsz tiered-distractors-plan.md.
const SEMANTIC_ONLY_COHORTS: &[(&str, &str, &str)] = &[];
fn supplement_allowed(level: &str, pos: &str, profile: &str) -> bool {
    !SEMANTIC_ONLY_COHORTS.contains(&(level, pos, profile))
}
