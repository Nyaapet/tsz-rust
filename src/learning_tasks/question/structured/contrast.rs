//! Exact sense alignment and formal, sourced exclusion for automatic options.
use super::*;
use crate::question_bank::{
    dto::QuestionCandidate,
    semantics::{Evidence, atoms},
};
use sqlx::types::Json;
use std::sync::Arc;

#[derive(Debug, Default)]
pub(super) struct Contrast {
    revision: Option<String>,
    by_word: HashMap<String, Vec<(String, String, Arc<Sense>)>>,
}

#[derive(Debug, Deserialize)]
struct Sense {
    labels: Vec<String>,
    gloss: String,
    classes: HashSet<String>,
    excludes: HashSet<String>,
    near: HashSet<String>,
    #[serde(default)]
    topic_keys: HashSet<String>,
}

#[derive(Clone)]
pub(super) struct Reading {
    pub(super) id: String,
    sense: Arc<Sense>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Relation {
    Overlap,
    Distinct,
    Unknown,
}

impl Reading {
    pub(super) fn gloss(&self) -> &str {
        &self.sense.gloss
    }

    pub(super) fn recall_topics(&self) -> impl Iterator<Item = &str> {
        self.sense
            .topic_keys
            .iter()
            .map(String::as_str)
            .filter(|key| {
                key.starts_with("wn:") || key.starts_with("sumo:") || key.starts_with("source:")
            })
    }

    pub(super) fn topic_quality(&self, other: &Self) -> u16 {
        let shared = self.sense.topic_keys.intersection(&other.sense.topic_keys);
        shared
            .map(|key| if key.starts_with("wn:") { 50 } else { 20 })
            .max()
            .unwrap_or_default()
    }

    pub(super) fn compare(&self, other: &Self) -> Relation {
        if self.id == other.id
            || self.sense.near.contains(&other.id)
            || other.sense.near.contains(&self.id)
            || self.sense.labels.iter().any(|left| {
                other
                    .sense
                    .labels
                    .iter()
                    .any(|right| meanings_overlap(left, right))
            })
        {
            Relation::Overlap
        } else if !self.sense.classes.is_disjoint(&other.sense.excludes)
            && !other.sense.classes.is_disjoint(&self.sense.excludes)
        {
            Relation::Distinct
        } else {
            Relation::Unknown
        }
    }
}

impl Contrast {
    pub(super) async fn open(tx: &mut Tx<'_>) -> Result<Self, AppError> {
        // The importer updates this row before replacing projections.
        let revision = sqlx::query_scalar(
            "SELECT revision FROM dictionary.multiselect_evidence_release FOR SHARE",
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        Ok(Self {
            revision,
            by_word: HashMap::new(),
        })
    }

    pub(super) fn revision(&self) -> Option<&str> {
        self.revision.as_deref()
    }

    pub(super) async fn prepare(
        &mut self,
        tx: &mut Tx<'_>,
        candidates: &[QuestionCandidate],
    ) -> Result<(), AppError> {
        if self.revision.is_none() {
            return Ok(());
        }
        let keys: BTreeSet<_> = candidates
            .iter()
            .flat_map(|row| row.accepted_spellings.iter().chain([&row.spelling]))
            .map(|word| key_v1(word))
            .filter(|key| !self.by_word.contains_key(key))
            .collect();
        if keys.is_empty() {
            return Ok(());
        }
        let keys: Vec<_> = keys.into_iter().collect();
        let rows: Vec<(String, String, String, Json<Sense>)> = sqlx::query_as(
            "SELECT spelling,pos,synset,evidence FROM dictionary.multiselect_evidence_senses
             WHERE spelling=ANY($1) ORDER BY spelling,pos,synset",
        )
        .bind(&keys)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        self.by_word
            .extend(keys.into_iter().map(|key| (key, Vec::new())));
        for (word, pos, id, Json(sense)) in rows {
            self.by_word
                .get_mut(&word)
                .expect("requested spelling")
                .push((pos, id, Arc::new(sense)));
        }
        Ok(())
    }

    pub(super) fn readings(&self, row: &QuestionCandidate) -> Vec<Reading> {
        let mut seen = HashSet::new();
        row.accepted_spellings
            .iter()
            .chain([&row.spelling])
            .filter_map(|word| self.by_word.get(&key_v1(word)))
            .flatten()
            .filter(|(pos, id, _)| pos == &row.part_of_speech && seen.insert(id.as_str()))
            .map(|(_, id, sense)| Reading {
                id: id.clone(),
                sense: Arc::clone(sense),
            })
            .collect()
    }

    pub(super) fn align(
        &self,
        row: &QuestionCandidate,
        evidence: &Evidence,
        terms: &[String],
    ) -> Option<Reading> {
        self.unique_alignment(row, evidence, terms).ok().flatten()
    }

    /// An absent translation may be reviewed. Multiple matches are a hard veto.
    pub(super) fn unique_alignment(
        &self,
        row: &QuestionCandidate,
        evidence: &Evidence,
        terms: &[String],
    ) -> Result<Option<Reading>, &'static str> {
        let Some((translations, glosses)) = evidence.aligned_labels(row, terms) else {
            return Ok(None);
        };
        let published: HashSet<_> = std::iter::once(&row.definition)
            .chain(terms)
            .flat_map(|text| atoms(text))
            .collect();
        let translated: HashSet<_> = translations.iter().flat_map(|text| atoms(text)).collect();
        let glosses: HashSet<_> = glosses.iter().map(|text| key_v1(text)).collect();
        let readings = self.readings(row);
        let mut matched = readings.into_iter().filter(|reading| {
            reading
                .sense
                .labels
                .iter()
                .flat_map(|s| atoms(s))
                .any(|term| published.contains(&term) && translated.contains(&term))
                || glosses.contains(&key_v1(&reading.sense.gloss))
        });
        let first = matched.next();
        if matched.next().is_some() {
            return Err("同一释义命中多个正式词典读法");
        }
        Ok(first)
    }

    pub(super) fn inventory(
        &self,
        row: &QuestionCandidate,
        evidence: &Evidence,
    ) -> Option<Vec<Reading>> {
        let readings = self.readings(row);
        if readings.is_empty() {
            return None;
        }
        // Every active dictionary reading must be represented. A listed but
        // untranslated WordNet reading remains in the inventory as a veto.
        for (translations, glosses) in evidence.complete_labels(&row.part_of_speech)? {
            let translated: HashSet<_> = translations.iter().flat_map(|text| atoms(text)).collect();
            let glosses: HashSet<_> = glosses.iter().map(|text| key_v1(text)).collect();
            if readings
                .iter()
                .filter(|r| {
                    r.sense
                        .labels
                        .iter()
                        .flat_map(|s| atoms(s))
                        .any(|term| translated.contains(&term))
                        || glosses.contains(&key_v1(&r.sense.gloss))
                })
                .take(2)
                .count()
                != 1
            {
                return None;
            }
        }
        Some(readings)
    }
}
