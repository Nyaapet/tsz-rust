//! Evidence extracted from the locally imported dictionary, never model inference.
use super::dto::QuestionCandidate;
use crate::{error::AppError, learning_tasks::repository::Tx, platform::text::key_v1};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::types::{Json, JsonRawValue};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Meaning {
    #[serde(skip)]
    id: Option<DictionarySenseId>,
    #[serde(default = "supported_default")]
    supported: bool,
    tags: Vec<String>,
    glosses: Vec<String>,
    equivalents: Vec<String>,
    parents: Vec<String>,
    children: Vec<String>,
    coordinates: Vec<String>,
    antonyms: Vec<String>,
    translations: Vec<String>,
    #[serde(skip)]
    topics: HashSet<String>,
    #[serde(skip)]
    translation_atoms: HashSet<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
pub(crate) struct DictionarySenseId {
    dataset_id: i64,
    pub(crate) source_key: String,
    index: usize,
}
#[derive(Serialize, sqlx::FromRow)]
struct Record<Meanings = Json<Vec<Meaning>>, Topics = Json<Vec<SenseTopics>>> {
    dataset_id: i64,
    source_key: String,
    pos: String,
    normalized_term: String,
    meanings: Option<Meanings>,
    sense_topics: Option<Topics>,
}

type DictionaryProjection = Record<Box<JsonRawValue>, Box<JsonRawValue>>;

#[derive(Default)]
struct ParsedDictionary {
    entries: HashMap<[u8; 32], Arc<Evidence>>,
    order: VecDeque<([u8; 32], usize)>,
    bytes: usize,
}

impl ParsedDictionary {
    fn insert(&mut self, key: [u8; 32], bytes: usize, evidence: Arc<Evidence>) {
        const MAX_PROJECTED_BYTES: usize = 4 * 1024 * 1024;
        if self.entries.contains_key(&key) || bytes > MAX_PROJECTED_BYTES / 8 {
            return;
        }
        while self.bytes + bytes > MAX_PROJECTED_BYTES || self.entries.len() >= 1024 {
            let Some((oldest, size)) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
            self.bytes -= size;
        }
        self.bytes += bytes;
        self.order.push_back((key, bytes));
        self.entries.insert(key, evidence);
    }
}

impl DictionaryProjection {
    fn decode(&self) -> Result<Record, serde_json::Error> {
        Ok(Record {
            dataset_id: self.dataset_id,
            source_key: self.source_key.clone(),
            pos: self.pos.clone(),
            normalized_term: self.normalized_term.clone(),
            meanings: self
                .meanings
                .as_ref()
                .map(|raw| serde_json::from_str(raw.get()).map(Json))
                .transpose()?,
            sense_topics: self
                .sense_topics
                .as_ref()
                .map(|raw| serde_json::from_str(raw.get()).map(Json))
                .transpose()?,
        })
    }
}

#[derive(Clone, Deserialize)]
struct SenseTopics {
    glosses: HashSet<String>,
    topics: HashSet<String>,
}
#[derive(Default, Clone)]
pub struct Evidence {
    pub complete: bool,
    senses: Vec<(String, Meaning)>,
    aliases: HashSet<String>,
    relatives: HashSet<String>,
    translations: HashSet<String>,
    glosses: Vec<HashSet<String>>,
    gloss_index: HashMap<String, Vec<usize>>,
    untranslated_motion: HashSet<Motion>,
}
#[derive(Default, Clone)]
pub struct Context {
    pub domains: HashSet<String>,
    pub related: HashSet<String>,
    topics: HashSet<String>,
    informative_gloss_terms: HashSet<String>,
    contrasts: HashSet<&'static str>,
    aligned_motion: HashSet<Motion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NounKind {
    Animal,
    Plant,
    ManufacturedObject,
    CompetitiveActivity,
}

// A shared destination alone does not make the verbs interchangeable.
// Only equivalent defining predicates with an explicit place argument
// supply exclusion evidence. Keep the direction of motion.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Motion {
    Arrive,
    Depart,
    Return,
    Enter,
}

fn motion_predicate(gloss: &str) -> Option<Motion> {
    let text = key_v1(gloss);
    let mut words = text
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty());
    if words.next()? != "to" {
        return None;
    }
    let motion = match words.next()? {
        "arrive" if matches!(words.next()?, "at" | "in") => Motion::Arrive,
        "depart" if words.next()? == "from" => Motion::Depart,
        "return" if words.next()? == "to" => Motion::Return,
        "enter" => Motion::Enter,
        _ => return None,
    };
    let object = words.find(|word| {
        !matches!(
            *word,
            "a" | "an" | "the" | "some" | "particular" | "given" | "specified"
        )
    })?;
    matches!(object, "place" | "location" | "destination").then_some(motion)
}

impl Meaning {
    fn historical(&self) -> bool {
        self.tags
            .iter()
            .any(|tag| matches!(tag.as_str(), "obsolete" | "archaic"))
    }

    fn current_lexical_sense(&self) -> bool {
        !self.historical()
            && !self
                .tags
                .iter()
                .any(|tag| matches!(tag.as_str(), "form-of" | "alt-of"))
    }

    fn motions(&self) -> impl Iterator<Item = Motion> + '_ {
        let literal = self.current_lexical_sense()
            && !self
                .tags
                .iter()
                .any(|tag| tag == "figuratively" || tag == "figurative");
        self.glosses
            .iter()
            .filter(move |_| literal)
            .filter_map(|g| motion_predicate(g))
    }

    fn noun_kind(&self) -> Option<NounKind> {
        // Only direct hypernyms with an unambiguous ontological reading are
        // usable here. General topics and coordinate terms are recall signals.
        let mut kinds = self.parents.iter().filter_map(|parent| {
            Some(match key_v1(parent).as_str() {
                "insect" => NounKind::Animal,
                "flowering plant" | "vascular plant" => NounKind::Plant,
                "manufactured object" => NounKind::ManufacturedObject,
                "competitive sport" => NounKind::CompetitiveActivity,
                _ => return None,
            })
        });
        let first = kinds.next()?;
        kinds.all(|kind| kind == first).then_some(first)
    }
}

fn supported_default() -> bool {
    true
}
fn words(values: &[String]) -> HashSet<String> {
    values
        .iter()
        .map(|s| key_v1(s))
        .filter(|s| !s.is_empty())
        .collect()
}
fn informative_domain(s: &str) -> bool {
    !matches!(
        s,
        "entity"
            | "thing"
            | "object"
            | "person"
            | "individual"
            | "being"
            | "organism"
            | "act"
            | "action"
            | "event"
            | "state"
            | "quality"
            | "abstraction"
            | "relation"
            | "process"
            | "sciences"
            | "science"
            | "lifestyle"
            | "hobbies"
            | "general"
            | "countable"
            | "uncountable"
    ) && s.len() > 1
}
/// Bounded to one generation pool. Only normalized text is shared, never
/// eligibility: ordinary definitions and reviewed terms use different rules.
#[derive(Default)]
pub(super) struct GlossCache {
    positions: HashMap<String, usize>,
    values: Vec<HashSet<String>>,
}

impl GlossCache {
    fn position(&mut self, text: &str) -> usize {
        if let Some(&index) = self.positions.get(text) {
            return index;
        }
        let index = self.values.len();
        self.values.push(atoms(text));
        self.positions.insert(text.to_owned(), index);
        index
    }

    fn pair(&mut self, a: &str, b: &str) -> (&HashSet<String>, &HashSet<String>) {
        if self.values.len() >= 2048 {
            self.positions.clear();
            self.values.clear();
        }
        let a = self.position(a);
        let b = self.position(b);
        (&self.values[a], &self.values[b])
    }

    pub(super) fn overlaps(&mut self, a: &str, b: &str) -> bool {
        let (a, b) = self.pair(a, b);
        meanings_intersect(a, b)
    }

    pub(super) fn reviewed_overlap(&mut self, a: &str, b: &str) -> bool {
        let (a, b) = self.pair(a, b);
        reviewed_intersect(a, b)
    }

    pub(super) fn conflicts_with_translations(
        &mut self,
        evidence: &Evidence,
        terms: &[String],
    ) -> bool {
        terms.iter().any(|term| {
            evidence
                .translations
                .iter()
                .any(|t| self.reviewed_overlap(term, t))
        })
    }
}

/// Whole gloss alternatives, not individual shared Chinese characters. Negation is preserved.
pub fn atoms(value: &str) -> HashSet<String> {
    key_v1(value)
        .split(['；', ';', ',', '，', '、', '/', '／', '|', '\n'])
        .map(|s| {
            s.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .map(|s| s.trim_end_matches('的').to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}
pub fn meanings_overlap(a: &str, b: &str) -> bool {
    meanings_intersect(&atoms(a), &atoms(b))
}

fn meanings_intersect(a: &HashSet<String>, b: &HashSet<String>) -> bool {
    a.iter()
        .any(|x| b.iter().any(|y| translation_overlap(x, y)))
}

pub(crate) fn translation_overlap(x: &str, y: &str) -> bool {
    x == y || (x.chars().count() >= 2 && y.chars().count() >= 2 && (x.contains(y) || y.contains(x)))
}

/// A reviewed one-character Chinese equivalent can describe a longer label
/// ("梨" / "梨子"). Use it only as exclusion evidence, never for alignment.
pub(crate) fn reviewed_term_overlaps(term: &str, other: &str) -> bool {
    reviewed_intersect(&atoms(term), &atoms(other))
}

fn reviewed_intersect(terms: &HashSet<String>, others: &HashSet<String>) -> bool {
    let is_single_han = |value: &str| {
        let mut chars = value.chars();
        chars.next().is_some_and(|c| {
            chars.next().is_none()
                && matches!(c as u32, 0x3400..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x2fa1f)
        })
    };
    terms.iter().any(|a| {
        others.iter().any(|b| {
            a == b
                || ((a.chars().count() >= 2 && b.chars().count() >= 2
                    || is_single_han(a)
                    || is_single_han(b))
                    && (a.contains(b) || b.contains(a)))
        })
    })
}
fn gloss_tokens(value: &str) -> HashSet<String> {
    key_v1(value)
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| {
            w.len() > 1
                && !matches!(
                    *w,
                    "the"
                        | "an"
                        | "to"
                        | "of"
                        | "or"
                        | "and"
                        | "in"
                        | "on"
                        | "at"
                        | "for"
                        | "with"
                        | "by"
                        | "from"
                        | "that"
                        | "which"
                        | "who"
                        | "as"
                        | "is"
                        | "be"
                        | "a"
                        | "any"
                        | "something"
                        | "someone"
                )
        })
        .map(|s| s.to_owned())
        .collect()
}
fn equivalence_terms(m: &Meaning) -> HashSet<String> {
    let mut aliases = words(&m.equivalents);
    for gloss in &m.glosses {
        let normalized = key_v1(gloss);
        for prefix in [
            "synonym of ",
            "alternative form of ",
            "alternative spelling of ",
            "variant of ",
            "same as ",
        ] {
            if let Some(rest) = normalized.strip_prefix(prefix) {
                let term = rest.split(['(', ';', '.']).next().unwrap_or("").trim();
                if !term.is_empty() {
                    aliases.insert(term.into());
                }
            }
        }
    }
    aliases
}
impl Evidence {
    fn from_senses(complete: bool, mut senses: Vec<(String, Meaning)>) -> Self {
        let aliases = senses
            .iter()
            .flat_map(|(_, m)| equivalence_terms(m))
            .collect();
        let relatives = senses
            .iter()
            .flat_map(|(_, m)| m.parents.iter().chain(&m.children))
            .map(|s| key_v1(s))
            .collect();
        let mut translations = HashSet::new();
        for (_, sense) in &mut senses {
            sense.translation_atoms = sense.translations.iter().flat_map(|t| atoms(t)).collect();
            translations.extend(sense.translation_atoms.iter().cloned());
        }
        let glosses: Vec<_> = senses
            .iter()
            .flat_map(|(_, m)| m.glosses.iter().map(|s| gloss_tokens(s)))
            .collect();
        let mut gloss_index: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, gloss) in glosses.iter().enumerate() {
            for word in gloss {
                gloss_index.entry(word.clone()).or_default().push(i);
            }
        }
        let complete = complete && senses.iter().all(|(_, m)| m.supported);
        let untranslated_motion = senses
            .iter()
            .filter(|(pos, sense)| pos == "verb" && sense.translations.is_empty())
            .flat_map(|(_, sense)| sense.motions())
            .collect();
        Self {
            complete,
            senses,
            aliases,
            relatives,
            translations,
            glosses,
            gloss_index,
            untranslated_motion,
        }
    }
    pub(crate) async fn load_for_structure(
        tx: &mut Tx<'_>,
        spellings: &[String],
    ) -> Result<Self, AppError> {
        Self::load_evidence(tx, spellings, true, true, false).await
    }

    // Both structured roles need topics, but only positive options may
    // derive evidence from an unindexed public dictionary record.
    pub(crate) async fn structured_groups(
        tx: &mut Tx<'_>,
        groups: HashSet<Vec<String>>,
        positive: bool,
    ) -> Result<HashMap<Vec<String>, Arc<Self>>, AppError> {
        Self::grouped(tx, groups, positive, true, false).await
    }

    pub(super) async fn bank_evidence(
        tx: &mut Tx<'_>,
        spellings: &[String],
        snapshot: bool,
    ) -> Result<Self, AppError> {
        Self::load_evidence(tx, spellings, false, false, snapshot).await
    }

    async fn load_evidence(
        tx: &mut Tx<'_>,
        spellings: &[String],
        allow_unindexed: bool,
        include_topics: bool,
        snapshot: bool,
    ) -> Result<Self, AppError> {
        // A missing/oversized projection invalidates the whole spelling: never ignore an unknown sense.
        let keys: Vec<_> = spellings.iter().map(|s| key_v1(s)).collect();
        let records: Vec<Record> = sqlx::query_as(if snapshot {
            include_str!("evidence.sql")
        } else {
            concat!(include_str!("evidence.sql"), " FOR SHARE OF c")
        })
        .bind(&keys)
        .bind(allow_unindexed)
        .bind(include_topics)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        Ok(Self::parse_records(&keys, records))
    }

    // Load each spelling once per publication page. Group only records for that
    // exact alias set: another candidate cannot fill a missing reading.
    pub(super) async fn load_groups(
        tx: &mut Tx<'_>,
        groups: HashSet<Vec<String>>,
    ) -> Result<HashMap<Vec<String>, Arc<Self>>, AppError> {
        Self::structured_groups(tx, groups, true).await
    }

    // Unlike structured choices, ordinary bank targets require indexed
    // evidence and never request topics (same flags as bank_evidence).
    pub(super) async fn load_bank_groups(
        tx: &mut Tx<'_>,
        groups: HashSet<Vec<String>>,
        snapshot: bool,
    ) -> Result<HashMap<Vec<String>, Arc<Self>>, AppError> {
        Self::grouped(tx, groups, false, false, snapshot).await
    }

    async fn grouped(
        tx: &mut Tx<'_>,
        groups: HashSet<Vec<String>>,
        allow_unindexed: bool,
        include_topics: bool,
        snapshot: bool,
    ) -> Result<HashMap<Vec<String>, Arc<Self>>, AppError> {
        if groups.is_empty() {
            return Ok(HashMap::new());
        }
        let mut keys: Vec<_> = groups.iter().flatten().map(|s| key_v1(s)).collect();
        keys.sort_unstable();
        keys.dedup();
        let records: Vec<DictionaryProjection> = sqlx::query_as(if snapshot {
            include_str!("evidence.sql")
        } else {
            concat!(include_str!("evidence.sql"), " FOR SHARE OF c")
        })
        .bind(&keys)
        .bind(allow_unindexed)
        .bind(include_topics)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let mut result = HashMap::new();
        for spellings in groups {
            let aliases: Vec<_> = spellings.iter().map(|s| key_v1(s)).collect();
            let own: Vec<_> = records
                .iter()
                .filter(|r| aliases.contains(&r.normalized_term))
                .collect();
            result.insert(spellings, Self::parse_group(&aliases, &own)?);
        }
        Ok(result)
    }

    fn parse_group(
        keys: &[String],
        records: &[&DictionaryProjection],
    ) -> Result<Arc<Self>, AppError> {
        static CACHE: LazyLock<Mutex<ParsedDictionary>> = LazyLock::new(Mutex::default);
        let bytes = serde_json::to_vec(&(keys, records)).map_err(AppError::internal)?;
        let key: [u8; 32] = Sha256::digest(&bytes).into();
        if let Ok(cache) = CACHE.lock()
            && let Some(evidence) = cache.entries.get(&key)
        {
            return Ok(Arc::clone(evidence));
        }
        let records = records
            .iter()
            .map(|row| row.decode())
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::internal)?;
        let evidence = Arc::new(Self::parse_records(keys, records));
        if evidence.complete
            && let Ok(mut cache) = CACHE.lock()
        {
            cache.insert(key, bytes.len(), Arc::clone(&evidence));
        }
        Ok(evidence)
    }

    fn parse_records(keys: &[String], records: Vec<Record>) -> Self {
        let represented: HashSet<_> = records.iter().map(|r| r.normalized_term.clone()).collect();
        let complete = !keys.is_empty()
            && keys.iter().all(|k| represented.contains(k))
            && records.iter().all(|r| {
                r.meanings.as_ref().is_some_and(|m| {
                    !m.is_empty()
                        && m.iter().all(|s| {
                            s.supported && (!s.glosses.is_empty() || !s.equivalents.is_empty())
                        })
                })
            });
        let mut senses = Vec::new();
        for r in records {
            if let Some(m) = r.meanings {
                for (index, mut sense) in m.0.into_iter().enumerate() {
                    sense.id = Some(DictionarySenseId {
                        dataset_id: r.dataset_id,
                        source_key: r.source_key.clone(),
                        index,
                    });
                    if let Some(Json(raw)) = &r.sense_topics {
                        // Bind to a unique dictionary gloss, including when the legacy
                        // cache was produced without topical fields.
                        let glosses = words(&sense.glosses);
                        let mut matching = raw.iter().filter(|m| m.glosses == glosses);
                        if let Some(only) = matching.next()
                            && matching.next().is_none()
                        {
                            sense.topics.clone_from(&only.topics);
                        }
                    }
                    senses.push((r.pos.clone(), sense));
                }
            }
        }
        Self::from_senses(complete, senses)
    }
    pub fn context(&self, target: &QuestionCandidate) -> Option<Context> {
        self.sense_context(target, &[])
    }

    /// Preserve existing definition alignment; use approved translations only when they
    /// identify exactly one dictionary sense, rather than combining ambiguous senses.
    pub(crate) fn choice_context(
        &self,
        target: &QuestionCandidate,
        equivalents: &[String],
    ) -> Option<Context> {
        self.context(target).or_else(|| {
            self.explicit_sense(target, equivalents)?;
            self.sense_context(target, equivalents)
        })
    }

    /// Identical copies of a reading under spelling aliases are one meaning.
    /// Conflicting glosses or relations for a shared translation are ambiguous.
    pub(super) fn ambiguous_choice(&self, row: &QuestionCandidate, terms: &[String]) -> bool {
        let mut matches = self.translation_matches(row, terms);
        let Some(first) = matches.next() else {
            return false;
        };
        matches.any(|r| {
            r.glosses != first.glosses
                || (r.translations != first.translations
                    && r.translations.iter().collect::<HashSet<_>>()
                        != first.translations.iter().collect::<HashSet<_>>())
                || r.equivalents != first.equivalents
                || r.tags != first.tags
                || r.parents != first.parents
                || r.children != first.children
                || r.antonyms != first.antonyms
                || r.coordinates != first.coordinates
        })
    }

    /// Exclusion only. The candidate must already have a unique translated reading.
    pub(super) fn conflicts_with_untranslated_reading(&self, candidate: &Context) -> bool {
        !self
            .untranslated_motion
            .is_disjoint(&candidate.aligned_motion)
    }

    pub(crate) fn conflicts_with_translations(&self, terms: &[String]) -> bool {
        terms.iter().any(|term| {
            self.translations
                .iter()
                .any(|translation| reviewed_term_overlaps(term, translation))
        })
    }

    pub(crate) fn recall_context(&self, pos: &str) -> Context {
        let mut context = Context::default();
        if self.complete {
            for sense in self.usable_senses(pos) {
                context.include(sense);
            }
        }
        context
    }

    fn usable_senses<'a, 'b>(
        &'a self,
        pos: &'b str,
    ) -> impl Iterator<Item = &'a Meaning> + use<'a, 'b> {
        self.senses.iter().filter_map(move |(part_of_speech, m)| {
            (part_of_speech == pos && m.current_lexical_sense()).then_some(m)
        })
    }

    /// Attested translations of a bare word, scoped to a single POS.
    /// Used only to compare visible forms, never to resolve a reading.
    pub(super) fn spelling_cues<'a, 'b>(
        &'a self,
        pos: &'b str,
    ) -> impl Iterator<Item = &'a str> + use<'a, 'b> {
        self.usable_senses(pos)
            .filter(|m| self.complete && m.supported)
            .flat_map(|m| &m.translations)
            .map(String::as_str)
    }

    fn translation_matches<'a, 'b>(
        &'a self,
        target: &'b QuestionCandidate,
        equivalents: &[String],
    ) -> impl Iterator<Item = &'a Meaning> + use<'a, 'b> {
        let mut target_atoms = atoms(&target.definition);
        target_atoms.extend(equivalents.iter().flat_map(|t| atoms(t)));
        self.usable_senses(&target.part_of_speech)
            .filter(move |m| !m.translation_atoms.is_disjoint(&target_atoms))
    }

    /// A fallback context or a match to several dictionary senses cannot identify a sense.
    pub(crate) fn explicit_sense(
        &self,
        target: &QuestionCandidate,
        equivalents: &[String],
    ) -> Option<&DictionarySenseId> {
        if !self.complete {
            return None;
        }
        let mut matched = self.translation_matches(target, equivalents);
        let id = matched.next()?.id.as_ref()?;
        matched.next().is_none().then_some(id)
    }

    /// Bind the reviewed translation and its source gloss to the same unique reading.
    pub(crate) fn review_reading(
        &self,
        row: &QuestionCandidate,
        terms: &[String],
    ) -> Option<(DictionarySenseId, Vec<String>, Vec<String>)> {
        let id = self.explicit_sense(row, terms)?;
        let (_, meaning) = self
            .senses
            .iter()
            .find(|(_, m)| m.id.as_ref() == Some(id))?;
        Some((
            id.clone(),
            meaning.translations.clone(),
            meaning.glosses.clone(),
        ))
    }

    pub(crate) fn aligned_labels(
        &self,
        target: &QuestionCandidate,
        equivalents: &[String],
    ) -> Option<(&[String], &[String])> {
        if !self.complete {
            return None;
        }
        let mut matches = self.translation_matches(target, equivalents);
        let meaning = matches.next()?;
        matches
            .next()
            .is_none()
            .then_some((&meaning.translations, &meaning.glosses))
    }

    pub(crate) fn complete_labels(
        &self,
        pos: &str,
    ) -> Option<impl Iterator<Item = (&[String], &[String])>> {
        // An unparsed redirect may hide another reading of this form.
        if !self.complete
            || self
                .senses
                .iter()
                .any(|(_, m)| !m.historical() && !m.current_lexical_sense())
        {
            return None;
        }
        Some(
            self.usable_senses(pos)
                .map(|m| (m.translations.as_slice(), m.glosses.as_slice())),
        )
    }

    pub(crate) fn overlaps_positive(
        &self,
        a: &QuestionCandidate,
        a_terms: &[String],
        b: &QuestionCandidate,
        b_terms: &[String],
    ) -> bool {
        let a_matches: Vec<_> = self.translation_matches(a, a_terms).collect();
        let b_matches: Vec<_> = self.translation_matches(b, b_terms).collect();
        match (a_matches.as_slice(), b_matches.as_slice()) {
            ([first], [second]) => {
                first.id == second.id
                    || first
                        .parents
                        .iter()
                        .chain(&second.parents)
                        .any(|parent| key_v1(parent) == key_v1(&a.spelling))
            }
            ([only], ambiguous) | (ambiguous, [only]) => {
                ambiguous.iter().any(|sense| sense.id == only.id)
            }
            _ => false,
        }
    }

    pub(crate) fn aligned_noun_kind(
        &self,
        target: &QuestionCandidate,
        equivalents: &[String],
    ) -> Option<NounKind> {
        if !self.complete || target.part_of_speech != "noun" {
            return None;
        }
        let mut matches = self.translation_matches(target, equivalents);
        let kind = matches.next()?.noun_kind()?;
        matches.next().is_none().then_some(kind)
    }

    /// A structure may admit readings absent from its displayed positives.
    /// Stop at current redirects or readings we cannot classify.
    pub(crate) fn noun_inventory(&self) -> Option<HashSet<NounKind>> {
        if !self.complete {
            return None;
        }
        self.senses
            .iter()
            .filter(|(_, sense)| !sense.historical())
            .map(|(pos, sense)| {
                (pos == "noun" && sense.current_lexical_sense())
                    .then(|| sense.noun_kind())
                    .flatten()
            })
            .collect::<Option<HashSet<_>>>()
            .filter(|kinds| !kinds.is_empty())
    }

    /// Only approved translations tied to this exact sense can disambiguate its dictionary
    /// reading. The whole-headword equivalents on QuestionCandidate serve exclusion only.
    pub(crate) fn sense_context(
        &self,
        target: &QuestionCandidate,
        equivalents: &[String],
    ) -> Option<Context> {
        if !self.complete {
            return None;
        }
        let mut matching: Vec<_> = self.translation_matches(target, equivalents).collect();
        // Unambiguous single-sense entries can still be used when Chinese translations are absent.
        if matching.is_empty() {
            let all: Vec<_> = self
                .usable_senses(&target.part_of_speech)
                .filter(|m| !m.glosses.is_empty())
                .collect();
            if all.len() != 1 || !all[0].translations.is_empty() {
                return None;
            }
            matching = all;
        }
        let mut context = Context::default();
        // Only an already aligned reading supplies translated ranking cues.
        // Never use a common domain to establish eligibility or resolve a tie.
        if let [only] = matching.as_slice() {
            if target.part_of_speech == "verb" && !only.translation_atoms.is_empty() {
                context.aligned_motion.extend(only.motions());
            }
            // An entry can have several peer groups (e.g. a letter can
            // be a document as well as a means of communication).
            context.contrasts.extend(peer_group(&target.definition));
            context
                .contrasts
                .extend(only.translations.iter().filter_map(|t| peer_group(t)));
            context.contrasts.extend(
                only.translations
                    .iter()
                    .flat_map(|t| t.split(['/', '／']))
                    .filter_map(contrast_domain),
            );
        }
        for meaning in matching {
            context.include(meaning);
        }
        Some(context)
    }
    fn matches_definition(&self, definition: &str) -> bool {
        atoms(definition).iter().any(|term| {
            self.translations
                .iter()
                .any(|label| translation_overlap(term, label))
        })
    }

    // The alias, hierarchy and English gloss checks below already inspect
    // both sides. Only the displayed definition check is directional.
    pub(super) fn conflicts_either_way(
        &self,
        other: &Self,
        target: &QuestionCandidate,
        candidate: &QuestionCandidate,
    ) -> bool {
        self.matches_definition(&candidate.definition) || self.conflicts(other, target, candidate)
    }

    pub fn conflicts(
        &self,
        other: &Self,
        target: &QuestionCandidate,
        candidate: &QuestionCandidate,
    ) -> bool {
        if !self.complete || !other.complete {
            return true;
        }
        let keys = |row: &QuestionCandidate| {
            row.accepted_spellings
                .iter()
                .chain(std::iter::once(&row.spelling))
                .map(|s| key_v1(s))
                .collect()
        };
        self.conflicts_with_keys(
            other,
            &keys(target),
            &keys(candidate),
            &atoms(&target.definition),
        )
    }

    pub(super) fn conflicts_with_keys(
        &self,
        other: &Self,
        a_keys: &HashSet<String>,
        b_keys: &HashSet<String>,
        definition: &HashSet<String>,
    ) -> bool {
        if !self.complete
            || !other.complete
            || !self.aliases.is_disjoint(&other.aliases)
            || !self.aliases.is_disjoint(b_keys)
            || !a_keys.is_disjoint(&other.aliases)
            || !a_keys.is_disjoint(b_keys)
            || !self.relatives.is_disjoint(b_keys)
            || !other.relatives.is_disjoint(a_keys)
        {
            return true;
        }
        if definition.iter().any(|term| {
            other
                .translations
                .iter()
                .any(|label| translation_overlap(term, label))
        }) {
            return true;
        }
        if self
            .glosses
            .iter()
            .any(|g| g.len() == 1 && (!g.is_disjoint(b_keys) || !g.is_disjoint(&other.aliases)))
        {
            return true;
        }
        for gloss in &other.glosses {
            if gloss.len() == 1
                && gloss
                    .iter()
                    .any(|w| a_keys.contains(w) || self.aliases.contains(w))
            {
                return true;
            }
            if gloss.len() < 2 {
                continue;
            }
            // IDs are dense. A counter can only increase, so stop as soon
            // as the original overlap threshold is met.
            let mut local = [0usize; 64];
            let mut spill;
            let shared = if self.glosses.len() <= local.len() {
                &mut local[..]
            } else {
                spill = vec![0; self.glosses.len()];
                &mut spill[..]
            };
            for word in gloss {
                if let Some(ids) = self.gloss_index.get(word) {
                    for &id in ids {
                        shared[id] += 1;
                        let n = shared[id];
                        if n >= 2 && n * 4 >= (self.glosses[id].len() + gloss.len() - n) * 3 {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}
// Elementary contrasts that sparse English glosses often miss. Match a
// whole alternative of the selected Chinese reading only. These groups
// confer no eligibility, synonym or translation evidence.
fn peer_group(definition: &str) -> Option<&'static str> {
    definition
        .split(['；', ';', '、'])
        .find_map(|part| match part.trim() {
            "纸" | "表格" | "信函" | "书籍" | "报纸" | "杂志" | "论文" | "文章" | "明信片"
            | "便条" | "剧本" => Some("printed material"),
            "食物" | "食品" | "菜肴" | "一道菜" | "点心" | "餐食" | "主食" => {
                Some("meal")
            }
            "厂房" | "工厂" | "建筑物" | "住宅" | "仓库" | "车站" | "商店" | "学校" | "医院"
            | "酒店" => Some("premises"),
            "田地" | "土地" | "空地" | "场地" | "公路" | "道路" | "地面" | "河岸" | "水域" => {
                Some("land use")
            }
            "字段" | "输入栏" | "数据表" | "记录" | "列表" => Some("data layout"),
            "传递" | "递给" | "拿走" | "拿来" | "交给" | "携带" | "搬运" | "递送" | "送给" => {
                Some("hand over")
            }
            "摆放" | "握住" | "安放" | "放置" | "举起" | "挪动" | "拿起" | "放下" => {
                Some("handling")
            }
            "跌落" | "起身" | "站立" | "奔跑" | "移动" | "跳跃" | "步行" | "爬行" | "转动" => {
                Some("movement")
            }
            "知道" | "认识" | "熟悉" | "发现" | "找到" | "记住" | "忘记" | "判断" | "辨认"
            | "核实" => Some("recognition"),
            "观看" | "聆听" | "看见" | "听见" | "演奏" | "演唱" | "展示" | "扮演" | "朗诵" => {
                Some("performance and reception")
            }
            "促进" | "制止" | "阻止" | "妨碍" | "推动" | "鼓励" | "限制" | "抑制" | "释放" => {
                Some("enable or prevent")
            }
            "指" | "指出" | "绘制" | "描绘" | "标示" | "标记" => {
                Some("visual indication")
            }
            "快速地" | "慢慢地" | "努力地" | "用力地" | "轻轻地" | "牢牢地" | "稳固地" => {
                Some("manner")
            }
            "更远地" | "向左" | "向右" | "向前" | "向后" | "向上" | "向下" | "向内" | "向外" => {
                Some("spatial adverb")
            }
            "近的" | "远的" | "短的" | "长的" | "接近的" | "遥远的" => {
                Some("distance")
            }
            "小的" | "大的" | "巨大的" | "更多的" | "少量的" | "微小的" | "大量的" => {
                Some("magnitude")
            }
            _ => None,
        })
}

fn contrast_domain(definition: &str) -> Option<&'static str> {
    definition
        .split(['；', ';', '、'])
        .find_map(|term| match term.trim() {
            "手" | "脚" | "肘部" | "手腕" | "脚踝" | "额头" | "后背" | "头部" | "面部" | "手臂"
            | "肩膀" | "腿" | "膝盖" | "颈部" => Some("body"),
            "零钱" | "找零" | "纸币" | "硬币" | "账单" | "餐馆账单" | "现金" | "支票" | "银行"
            | "存款" => Some("payment"),
            "信函" | "电话" | "通话" | "邮件" | "短信" | "电报" | "便条" | "明信片" => {
                Some("communication")
            }
            "书籍" | "论文" | "文章" | "故事" | "小说" | "剧本" | "诗歌" | "杂志" | "报纸" => {
                Some("writing")
            }
            "课程" | "课次" | "学期" | "学年" | "班级" | "课时" | "学科" => {
                Some("school")
            }
            "比赛" | "竞赛" | "平局" | "得分单位" | "比分" | "胜利" | "决赛" => {
                Some("competition")
            }
            "询问" | "提问" | "回答" | "告诉" | "告知" | "请求" | "命令" | "下令" | "建议" => {
                Some("speech")
            }
            "听见" | "听到" | "聆听" | "看见" | "看到" | "观看" | "注视" | "观察" | "察觉" => {
                Some("perception")
            }
            "行走" | "奔跑" | "跑步" | "步行" | "骑行" | "游泳" | "爬行" => {
                Some("locomotion")
            }
            "抵达" | "到来" | "出发" | "离开" | "前往" | "到达" | "返回" | "经过" | "路过"
            | "转向" | "拐弯" => Some("travel"),
            "交给" | "递给" | "带来" | "拿来" | "携带" | "搬运" | "拿走" | "送给" => {
                Some("transfer")
            }
            "摆放" | "放置" | "安放" | "安置" | "挪动" | "放下" | "取下" | "拿起" | "握住"
            | "举起" => Some("placement"),
            "通知" | "通知书" | "公告" | "文件" | "表格" | "数据表" | "清单" | "列表" | "名册"
            | "订单" | "收据" | "合同" => Some("document"),
            "增加" | "减少" | "上升" | "下降" | "提高" | "降低" | "增长" | "缩小" | "扩大" => {
                Some("quantity")
            }
            "开端" | "起点" | "终点" | "开始" | "结束" | "中断" | "暂停" | "间歇" | "休息"
            | "继续" => Some("phase"),
            "小的" | "巨大的" | "微小的" | "庞大的" | "大的" | "长的" | "短的" | "宽的"
            | "窄的" | "高的" | "矮的" => Some("dimension"),
            "通常" | "经常" | "往往" | "偶尔" | "有时" | "总是" | "从不" | "很少" | "时常" => {
                Some("frequency")
            }
            "今天" | "昨天" | "明天" | "现在" | "过去" | "将来" | "提早" | "推迟" | "最近"
            | "稍后" | "随后" => Some("time"),
            "向左" | "向右" | "向前" | "向后" | "向上" | "向下" | "向内" | "向外" => {
                Some("direction")
            }
            "白天" | "夜间" | "夜晚" | "上午" | "下午" | "早晨" | "傍晚" | "中午" | "午夜"
            | "一天" | "小时" | "分钟" => Some("day"),
            "正常的" | "常见的" | "普通的" | "异常的" | "罕见的" | "特殊的" | "不寻常的" => {
                Some("normality")
            }
            "房间" | "房子" | "建筑物" | "公寓" | "住宅" | "楼房" | "大楼" | "书房" | "卧室"
            | "客厅" => Some("building"),
            "预订" | "预约" | "订购" | "购买" | "出售" | "租用" | "退订" | "付款" => {
                Some("commerce")
            }
            "种植" | "播种" | "发芽" | "收割" | "生长" | "发育" | "开花" | "授粉" | "结果实" => {
                Some("growth")
            }
            "演员" | "导演" | "编剧" | "制片人" | "歌手" | "作曲家" => {
                Some("performing arts roles")
            }
            "电影" | "电视剧" | "戏剧" | "音乐剧" | "歌剧" => Some("production"),
            "演奏" | "演唱" | "扮演" | "朗诵" | "演出" => Some("performance"),
            _ => None,
        })
}

impl Context {
    fn include(&mut self, meaning: &Meaning) {
        self.domains.extend(
            meaning
                .parents
                .iter()
                .map(|s| key_v1(s))
                .filter(|s| informative_domain(s)),
        );
        self.related.extend(words(&meaning.antonyms));
        self.related.extend(words(&meaning.coordinates));
        self.informative_gloss_terms.extend(
            meaning
                .glosses
                .iter()
                .flat_map(|text| gloss_tokens(text))
                .filter(|term| {
                    informative_domain(term)
                        && !matches!(
                            term.as_str(),
                            "usually"
                                | "especially"
                                | "specific"
                                | "particular"
                                | "certain"
                                | "type"
                                | "kind"
                                | "group"
                                | "form"
                                | "part"
                                | "way"
                                | "used"
                                | "use"
                                | "using"
                                | "given"
                                | "make"
                                | "made"
                                | "become"
                                | "cause"
                                | "people"
                                | "someone"
                                | "something"
                                | "associated"
                                | "relating"
                                | "related"
                                | "often"
                                | "such"
                                | "generally"
                                | "typically"
                                | "sometimes"
                                | "various"
                        )
                }),
        );
        self.topics.extend(
            meaning
                .topics
                .iter()
                .filter(|topic| {
                    informative_domain(topic)
                        && !matches!(
                            topic.as_str(),
                            "natural-sciences"
                                | "physical-sciences"
                                | "human-sciences"
                                | "arts"
                                | "entertainment"
                        )
                })
                .cloned(),
        );
    }

    pub(super) fn has_named_contrast(&self) -> bool {
        !self.related.is_empty()
    }

    // These are ranking signals for the aligned readings. Whole-headword
    // conflict checks remain separate and run before any set can be selected.
    pub(super) fn distractor_affinity(
        &self,
        target: &QuestionCandidate,
        other: &Self,
        candidate: &QuestionCandidate,
    ) -> u32 {
        if target.part_of_speech != candidate.part_of_speech {
            return 0;
        }
        let relation = self.quality(target, other, candidate).unwrap_or_default();
        let common = self
            .informative_gloss_terms
            .intersection(&other.informative_gloss_terms)
            .count();
        let topic = self.topic_quality(other);
        let lexical = if common >= 2 {
            32 + 8 * common.min(4) as u32
        } else if common == 1 && topic > 0 {
            18
        } else if self
            .informative_gloss_terms
            .contains(&key_v1(&candidate.spelling))
            || other
                .informative_gloss_terms
                .contains(&key_v1(&target.spelling))
        {
            24
        } else {
            0
        };
        let left = contrast_domain(&target.definition);
        let right = contrast_domain(&candidate.definition);
        let aligned_contrast = |domain: &str| {
            // These broad buckets also contain distinct uses of broad verbs
            // and nouns. Require independent reading evidence before treating
            // a shared label as a contrast.
            !matches!(domain, "travel" | "normality" | "phase" | "time")
                || relation > 0
                || common > 0
                || topic > 0
        };
        let contrast = left.is_some_and(|d| {
            aligned_contrast(d) && (Some(d) == right || other.contrasts.contains(d))
        }) || right
            .is_some_and(|d| aligned_contrast(d) && self.contrasts.contains(d))
            || self
                .contrasts
                .intersection(&other.contrasts)
                .any(|d| aligned_contrast(d));
        u32::from(relation) * 3 + lexical + u32::from(topic) / 3 + 48 * u32::from(contrast)
    }

    pub(crate) fn topic_quality(&self, other: &Self) -> u16 {
        let shared = self.topics.intersection(&other.topics).take(3).count() as u16;
        if shared == 0 { 0 } else { 40 + 5 * shared }
    }

    pub(crate) fn quality(
        &self,
        target: &QuestionCandidate,
        c: &Context,
        candidate: &QuestionCandidate,
    ) -> Option<u16> {
        self.quality_by_key(&key_v1(&target.spelling), c, &key_v1(&candidate.spelling))
    }

    pub(super) fn quality_by_key(&self, target: &str, c: &Context, candidate: &str) -> Option<u16> {
        let direct = self.related.contains(candidate) || c.related.contains(target);
        let common = self.domains.intersection(&c.domains).count();
        if !direct && common == 0 {
            return None;
        }
        // Shared hypernyms and explicit contrast come before level/spelling tie breakers.
        Some((if direct { 100 } else { 0 }) + (common.min(10) as u16) * 10)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_meanings_replace_shared_character_veto() {
        assert!(!meanings_overlap("牛奶；奶", "奶酪；干酪"));
        assert!(!meanings_overlap("医生", "学生"));
        assert!(meanings_overlap("结束；完成", "完成"));
        assert!(meanings_overlap("苦涩的", "苦涩"));
        assert!(!meanings_overlap("有声的", "无声的"));
    }
}

#[cfg(test)]
mod evidence_tests {
    use super::super::dto::QuestionSource;
    use super::*;
    use serde_json::json;
    use uuid::Uuid;
    fn candidate(word: &str, definition: &str) -> QuestionCandidate {
        QuestionCandidate {
            candidate_ref: word.into(),
            content_fingerprint: word.into(),
            spelling: word.into(),
            part_of_speech: "noun".into(),
            level: "A1".into(),
            definition: definition.into(),
            other_definitions: vec![],
            accepted_spellings: vec![word.into()],
            answer_profile: "BrE".into(),
            form_type: "base".into(),
            teaching_eligible: true,
            source: QuestionSource {
                entry_id: Uuid::now_v7(),
                publication_id: Uuid::nil(),
                pos_id: Uuid::nil(),
                sense_id: Uuid::nil(),
                definition_id: Uuid::nil(),
                form_id: Uuid::nil(),
            },
        }
    }
    fn evidence(values: serde_json::Value) -> Evidence {
        Evidence::from_senses(
            true,
            serde_json::from_value::<Vec<Meaning>>(values)
                .unwrap()
                .into_iter()
                .map(|m| ("noun".into(), m))
                .collect(),
        )
    }
    #[test]
    fn dictionary_reuse_requires_the_entire_current_alias_projection() {
        let keys = vec!["harbor".to_owned()];
        let mut row = DictionaryProjection {
            dataset_id: 2,
            source_key: "harbor:1".into(),
            pos: "noun".into(),
            normalized_term: "harbor".into(),
            meanings: Some(
                serde_json::value::to_raw_value(&json!([
                    {"glosses":["a sheltered port"],"translations":["港口"]}
                ]))
                .unwrap(),
            ),
            sense_topics: None,
        };
        let port = candidate("harbor", "港口");
        let first = Evidence::parse_group(&keys, &[&row]).unwrap();
        assert!(first.context(&port).is_some());
        let second = Evidence::parse_group(&keys, &[&row]).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(
            !Evidence::parse_group(&["harbor".into(), "harbour".into()], &[&row])
                .unwrap()
                .complete
        );
        row.sense_topics = Some(
            serde_json::value::to_raw_value(&json!([
                {"glosses":["a sheltered port"],"topics":["nautical"]}
            ]))
            .unwrap(),
        );
        let updated = Evidence::parse_group(&keys, &[&row]).unwrap();
        assert!(updated.context(&port).unwrap().topics.contains("nautical"));
        row.meanings = Some(
            serde_json::value::to_raw_value(&json!([
                {"glosses":["a place of refuge"],"translations":["避难所"]}
            ]))
            .unwrap(),
        );
        assert!(
            Evidence::parse_group(&keys, &[&row])
                .unwrap()
                .context(&port)
                .is_none()
        );
        row.meanings = None;
        assert!(!Evidence::parse_group(&keys, &[&row]).unwrap().complete);
        assert!(first.context(&port).is_some());
    }

    #[test]
    fn scoped_equivalents_align_long_definitions_without_borrowing_other_senses() {
        let mut target = candidate("germination", "种子或孢子开始生长并发育的过程。");
        target.other_definitions = vec!["萌生".into()];
        let ev = evidence(json!([
            {"translations":["发芽"],"glosses":["beginning of plant growth"],"parents":["botany"]},
            {"translations":["萌生"],"glosses":["origin of an idea"],"parents":["cognition"]}
        ]));
        assert!(ev.context(&target).is_none());
        let ctx = ev.sense_context(&target, &["发芽".into()]).unwrap();
        assert!(ctx.domains.contains("botany"));
        assert!(!ctx.domains.contains("cognition"));
    }

    #[test]
    fn printed_material_requires_the_selected_reading_and_matching_part_of_speech() {
        let evidence = evidence(json!([
            {"translations":["信函"],"glosses":["a written message"]},
            {"translations":["字母"],"glosses":["a character in an alphabet"]}
        ]));
        let mut paper = candidate("paper", "纸");
        let paper_context = Context {
            contrasts: HashSet::from(["printed material"]),
            ..Context::default()
        };
        let letter = candidate("letter", "信函");
        let alphabet = candidate("letter", "字母");
        let selected = evidence.context(&letter).unwrap();
        assert!(selected.distractor_affinity(&letter, &paper_context, &paper) >= 30);
        let other = evidence.context(&alphabet).unwrap();
        assert_eq!(
            other.distractor_affinity(&alphabet, &paper_context, &paper),
            0
        );
        paper.part_of_speech = "verb".into();
        assert_eq!(
            selected.distractor_affinity(&letter, &paper_context, &paper),
            0
        );
    }

    #[test]
    fn broad_labels_are_not_a_contrast_by_themselves() {
        for (a, b) in [
            ("种类", "属"),
            ("获悉", "了解"),
            ("奔跑", "到达"),
            ("表演", "播出"),
        ] {
            assert!(!contrast_domain(a).is_some_and(|d| contrast_domain(b) == Some(d)));
        }
        assert!(contrast_domain("向左").is_some_and(|d| contrast_domain("向右") == Some(d)));
    }

    #[test]
    fn only_aligned_translations_supply_a_contrast_for_long_labels() {
        let entry = evidence(json!([
            {"translations":["肘部"],"glosses":["joint of the arm"]},
            {"translations":["弯头"],"glosses":["a pipe fitting"]}
        ]));
        let mut target = candidate("elbow", "上臂和前臂相连的部位");
        let hand = candidate("hand", "手");
        let affinity = |target: &QuestionCandidate, term: &str| {
            let ctx = entry.sense_context(target, &[term.into()]).unwrap();
            ctx.distractor_affinity(target, &Context::default(), &hand)
        };
        assert!(affinity(&target, "肘部") >= 30);
        target.definition = "管道转弯处的连接件".into();
        assert_eq!(affinity(&target, "弯头"), 0);
        assert!(entry.choice_context(&target, &[]).is_none());
        assert!(entry.ambiguous_choice(&target, &["肘部".into(), "弯头".into()]));
    }

    #[test]
    fn contrast_uses_only_the_aligned_chinese_reading() {
        let label = candidate("hand", "手");
        let body = candidate("back", "后背；背部");
        let direction = candidate("back", "后方");
        let context = Context::default();
        assert!(
            context.distractor_affinity(&label, &context, &body)
                > context.distractor_affinity(&label, &context, &direction)
        );
    }

    #[test]
    fn semantic_siblings_qualify_while_spelling_neighbours_do_not() {
        let apple = candidate("apple", "苹果");
        let orange = candidate("orange", "橙子");
        let airport = candidate("airport", "机场");
        let a = evidence(
            json!([{"parents":["fruit"],"glosses":["red orchard fruit"],"translations":["苹果"]}]),
        );
        let b = evidence(
            json!([{"parents":["fruit"],"glosses":["juicy citrus fruit"],"translations":["橙子"]}]),
        );
        let c = evidence(
            json!([{"parents":["transport facility"],"glosses":["aircraft landing facility"],"translations":["机场"]}]),
        );
        let ctx = a.context(&apple).unwrap();
        let orange_context = b.choice_context(&orange, &[]).unwrap();
        assert!(ctx.quality(&apple, &orange_context, &orange).is_some());
        assert!(!a.conflicts(&b, &apple, &orange));
        let airport_context = c.choice_context(&airport, &[]).unwrap();
        assert!(ctx.quality(&apple, &airport_context, &airport).is_none());
    }
    #[test]
    fn list_conflicts_preserve_the_reverse_definition_check() {
        let bank = candidate("bank", "银行");
        let coast = candidate("shore", "河岸");
        let bank_evidence = evidence(json!([
            {"glosses":["financial institution"],"translations":["银行"]},
            {"glosses":["land beside a river"],"translations":["岸边；河岸"]}
        ]));
        let shore = evidence(json!([{"glosses":["a strip of land near water"]}]));
        assert!(bank_evidence.conflicts_either_way(&shore, &bank, &coast));
        assert!(shore.conflicts_either_way(&bank_evidence, &coast, &bank));
    }

    #[test]
    fn synonyms_alt_forms_and_hidden_second_senses_are_rejected() {
        let a = candidate("finish", "结束；完成");
        let b = candidate("terminate", "终止");
        let target =
            evidence(json!([{"glosses":["bring activity to an end"],"equivalents":["end"]}]));
        for hidden in [
            json!({"equivalents":["end"]}),
            json!({"equivalents":["finish"]}),
            json!({"translations":["完成"]}),
            json!({"glosses":["To finish."]}),
        ] {
            let other = evidence(
                json!([{"parents":["activity"],"glosses":["perform ordinary work"]},hidden]),
            );
            assert!(target.conflicts(&other, &a, &b));
        }
    }
    #[test]
    fn ambiguous_unaligned_and_missing_dictionary_evidence_fails_closed() {
        let bank = candidate("bank", "银行");
        let e = evidence(
            json!([{"parents":["financial institution"],"glosses":["institution accepting deposits"]},{"parents":["landform"],"glosses":["land alongside a river"]}]),
        );
        assert!(e.context(&bank).is_none());
        assert!(Evidence::default().context(&bank).is_none());
        let mismatched = evidence(
            json!([{"parents":["financial institution"],"glosses":["institution accepting deposits"],"translations":["金融机构"]}]),
        );
        assert!(mismatched.context(&bank).is_none());
        let aligned = evidence(
            json!([{"parents":["financial institution"],"glosses":["institution accepting deposits"],"translations":["银行"]},{"parents":["landform"],"glosses":["land alongside a river"]}]),
        );
        assert_eq!(
            aligned.context(&bank).unwrap().domains,
            HashSet::from(["financial institution".into()])
        );
    }
    #[test]
    fn broad_parent_answers_and_equivalent_english_glosses_are_rejected() {
        let a = candidate("apple", "苹果");
        let b = candidate("fruit", "水果");
        let e = evidence(json!([{"parents":["fruit"],"glosses":["red orchard fruit"]}]));
        let f = evidence(json!([{"glosses":["edible plant product"]}]));
        assert!(e.conflicts(&f, &a, &b));
        let single = evidence(json!([{"glosses":["pear"]}]));
        assert!(single.conflicts(&f, &a, &candidate("pear", "梨")));
        let other = evidence(json!([{"glosses":["a red orchard fruit"]}]));
        assert!(e.conflicts(&other, &a, &candidate("untracked_synonym", "别名")));
    }
}

#[cfg(test)]
pub(super) fn verb_evidence_for_test(senses: serde_json::Value) -> Evidence {
    let meanings: Vec<Meaning> = serde_json::from_value(senses).unwrap();
    Evidence::from_senses(
        true,
        meanings
            .into_iter()
            .map(|sense| ("verb".into(), sense))
            .collect(),
    )
}
