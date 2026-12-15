//! Evidence extracted from the locally imported dictionary, never model inference.
use super::dto::QuestionCandidate;
use crate::{error::AppError, learning_tasks::repository::Tx, platform::text::key_v1};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use std::collections::{HashMap, HashSet};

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
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
pub(crate) struct DictionarySenseId {
    dataset_id: i64,
    pub(crate) source_key: String,
    index: usize,
}
#[derive(Clone, sqlx::FromRow)]
struct Record {
    dataset_id: i64,
    source_key: String,
    pos: String,
    normalized_term: String,
    meanings: Option<Json<Vec<Meaning>>>,
    sense_topics: Option<Json<Vec<SenseTopics>>>,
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
}
#[derive(Default, Clone)]
pub struct Context {
    pub domains: HashSet<String>,
    pub related: HashSet<String>,
    topics: HashSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NounKind {
    Animal,
    Plant,
    ManufacturedObject,
    CompetitiveActivity,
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
    let a = atoms(a);
    let b = atoms(b);
    a.iter().any(|x| {
        b.iter().any(|y| {
            x == y
                || (x.chars().count() >= 2
                    && y.chars().count() >= 2
                    && (x.contains(y) || y.contains(x)))
        })
    })
}

/// A reviewed one-character Chinese equivalent can describe a longer label
/// ("梨" / "梨子"). Use it only as exclusion evidence, never for alignment.
pub(crate) fn reviewed_term_overlaps(term: &str, other: &str) -> bool {
    let is_single_han = |value: &str| {
        let mut chars = value.chars();
        chars.next().is_some_and(|c| {
            chars.next().is_none()
                && matches!(c as u32, 0x3400..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x2fa1f)
        })
    };
    let terms = atoms(term);
    let others = atoms(other);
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
    fn from_senses(complete: bool, senses: Vec<(String, Meaning)>) -> Self {
        let aliases = senses
            .iter()
            .flat_map(|(_, m)| equivalence_terms(m))
            .collect();
        let relatives = senses
            .iter()
            .flat_map(|(_, m)| m.parents.iter().chain(&m.children))
            .map(|s| key_v1(s))
            .collect();
        let translations = senses
            .iter()
            .flat_map(|(_, m)| m.translations.iter().flat_map(|s| atoms(s)))
            .collect();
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
        Self {
            complete,
            senses,
            aliases,
            relatives,
            translations,
            glosses,
            gloss_index,
        }
    }
    pub async fn load(tx: &mut Tx<'_>, spellings: &[String]) -> Result<Self, AppError> {
        Self::load_evidence(tx, spellings, false, false).await
    }

    pub(crate) async fn load_for_structure(
        tx: &mut Tx<'_>,
        spellings: &[String],
    ) -> Result<Self, AppError> {
        Self::load_evidence(tx, spellings, true, true).await
    }

    pub(crate) async fn load_structured_distractor(
        tx: &mut Tx<'_>,
        spellings: &[String],
    ) -> Result<Self, AppError> {
        Self::load_evidence(tx, spellings, false, true).await
    }

    async fn load_evidence(
        tx: &mut Tx<'_>,
        spellings: &[String],
        allow_unindexed: bool,
        include_topics: bool,
    ) -> Result<Self, AppError> {
        // A missing/oversized projection invalidates the whole spelling: never ignore an unknown sense.
        let keys: Vec<_> = spellings.iter().map(|s| key_v1(s)).collect();
        let records: Vec<Record> = sqlx::query_as(include_str!("evidence.sql"))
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
    ) -> Result<HashMap<Vec<String>, Self>, AppError> {
        if groups.is_empty() {
            return Ok(HashMap::new());
        }
        let mut keys: Vec<_> = groups.iter().flatten().map(|s| key_v1(s)).collect();
        keys.sort_unstable();
        keys.dedup();
        let records: Vec<Record> = sqlx::query_as(include_str!("evidence.sql"))
            .bind(&keys)
            .bind(true)
            .bind(true)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        let mut result = HashMap::new();
        for spellings in groups {
            let aliases: Vec<_> = spellings.iter().map(|s| key_v1(s)).collect();
            let own = records
                .iter()
                .filter(|r| aliases.contains(&r.normalized_term))
                .cloned()
                .collect();
            result.insert(spellings, Self::parse_records(&aliases, own));
        }
        Ok(result)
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

    fn translation_matches<'a, 'b>(
        &'a self,
        target: &'b QuestionCandidate,
        equivalents: &[String],
    ) -> impl Iterator<Item = &'a Meaning> + use<'a, 'b> {
        let mut target_atoms = atoms(&target.definition);
        target_atoms.extend(equivalents.iter().flat_map(|t| atoms(t)));
        self.usable_senses(&target.part_of_speech).filter(move |m| {
            m.translations
                .iter()
                .any(|t| !atoms(t).is_disjoint(&target_atoms))
        })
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
        for meaning in matching {
            context.include(meaning);
        }
        Some(context)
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
        let a_keys: HashSet<_> = target
            .accepted_spellings
            .iter()
            .chain(std::iter::once(&target.spelling))
            .map(|s| key_v1(s))
            .collect();
        let b_keys: HashSet<_> = candidate
            .accepted_spellings
            .iter()
            .chain(std::iter::once(&candidate.spelling))
            .map(|s| key_v1(s))
            .collect();
        let a_aliases: HashSet<_> = self.aliases.union(&a_keys).cloned().collect();
        let b_aliases: HashSet<_> = other.aliases.union(&b_keys).cloned().collect();
        if !a_aliases.is_disjoint(&b_aliases)
            || !self.relatives.is_disjoint(&b_keys)
            || !other.relatives.is_disjoint(&a_keys)
        {
            return true;
        }
        if other
            .translations
            .iter()
            .any(|t| meanings_overlap(&target.definition, t))
        {
            return true;
        }
        if self
            .glosses
            .iter()
            .any(|g| g.len() == 1 && !g.is_disjoint(&b_aliases))
        {
            return true;
        }
        for gloss in &other.glosses {
            if gloss.len() == 1 && gloss.iter().any(|w| a_aliases.contains(w)) {
                return true;
            }
            let mut shared: HashMap<usize, usize> = HashMap::new();
            for word in gloss {
                if let Some(ids) = self.gloss_index.get(word) {
                    for id in ids {
                        *shared.entry(*id).or_default() += 1;
                    }
                }
            }
            if shared
                .into_iter()
                .any(|(i, n)| n >= 2 && n * 4 >= (self.glosses[i].len() + gloss.len() - n) * 3)
            {
                return true;
            }
        }
        false
    }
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
        let direct = self.related.contains(&key_v1(&candidate.spelling))
            || c.related.contains(&key_v1(&target.spelling));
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
