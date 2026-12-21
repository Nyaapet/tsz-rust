//! Wordlist authors select the positive meanings. Never persist a distractor
//! assignment on a word. The deterministic preview and the per-attempt draw
//! share exactly the same eligibility checks.
use super::{
    dto::{BankQuestionContent, BankQuestionOption, QuestionCandidate as Row},
    learning::ChoiceSnapshot,
    semantics::{Context, Evidence, atoms, meanings_overlap, reviewed_term_overlaps},
    source,
};
use crate::{
    error::AppError,
    learning_tasks::{
        dto::{LearningContext, LearningOption},
        question::{
            AnswerSnapshot, Candidate, LearningSource,
            structured::{MultiSelectOption, MultiSelectSnapshot},
        },
        repository::{QuestionRow, Tx},
    },
    platform::text::key_v1,
    wordlists::dto::WordlistMeaningSelection,
};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use std::collections::{BTreeSet, HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

mod fields;
mod skills;
use fields::{Fields, Topics};

pub(crate) const VERSION: &str = "list_meanings_v1";
type Key = (Uuid, Uuid);
type Membership = (Uuid, Uuid, Option<Json<WordlistMeaningSelection>>);
type Synonyms = (HashSet<Uuid>, HashSet<String>);
#[derive(Default)]
pub(crate) struct Pool {
    pub(crate) prepare: bool,
    use_rank_cache: bool,
    pub(crate) queue: crate::learning_tasks::question::structured::WordlistQueue,
    skill_scope: Option<skills::Scope>,
    overlapping: HashSet<Key>,
    selections: HashMap<Key, WordlistMeaningSelection>,
    members: HashSet<Key>,
    rows: Vec<Row>,
    spelling_fields: HashMap<(Uuid, Uuid, Uuid), Fields>,
    evidence: HashMap<Vec<String>, std::sync::Arc<Evidence>>,
    synonyms: HashMap<Uuid, Synonyms>,
    equivalents: HashMap<(Uuid, Uuid), Vec<String>>,
    extras: HashMap<String, u8>,
    extras_ids: HashSet<Uuid>,
    ambiguous: HashSet<Uuid>,
}
struct Ranked<'a> {
    row: &'a Row,
    context: Context,
    evidence: &'a Evidence,
    synonyms: &'a Synonyms,
    terms: &'a [String],
    local: bool,
    score: u32,
    display_length: usize,
    related: bool,
    label: Fields,
    spelling: Fields,
    contrast: u8,
    topics: Topics,
    spare: u32,
}
impl Ranked<'_> {
    fn excludes(&self, other: &Self) -> bool {
        let a = self.row;
        let b = other.row;
        a.source.entry_id == b.source.entry_id
            || self.synonyms.0.contains(&b.source.entry_id)
            || b.accepted_spellings
                .iter()
                .any(|k| self.synonyms.1.contains(&key_v1(k)))
            || a.other_definitions
                .iter()
                .chain([&a.definition])
                .any(|s| meanings_overlap(s, &b.definition))
            || reviewed_alternate_meaning(&a.accepted_spellings, &b.definition)
            || self
                .evidence
                .conflicts_with_untranslated_reading(&other.context)
            || other.evidence.conflicts_with_translations(self.terms)
            || self.terms.iter().any(|term| {
                b.other_definitions
                    .iter()
                    .chain([&b.definition])
                    .chain(other.terms)
                    .any(|d| reviewed_term_overlaps(term, d))
            })
    }
    fn compatible(&self, other: &Self) -> bool {
        !self.excludes(other)
            && !other.excludes(self)
            && !self
                .evidence
                .conflicts_either_way(other.evidence, self.row, other.row)
    }
    fn rank_score(&mut self, positive: &[Self], reverse: bool) {
        self.score = positive
            .iter()
            .map(|target| {
                let affinity =
                    target
                        .context
                        .distractor_affinity(target.row, &self.context, self.row);
                // The Chinese side exposes one specific reading. Only the
                // bare English side can evoke another attested reading.
                let (word, label) = if reverse {
                    (&*self, target)
                } else {
                    (target, &*self)
                };
                let mut strength = 0;
                if word.row.part_of_speech == label.row.part_of_speech {
                    strength = word.label.contrast(word.spelling, label.label);
                    if word.topics.matches(label.topics) {
                        strength = (strength + 6).min(32);
                    }
                    if reverse && similar_spelling(&word.row.spelling, &label.row.spelling) {
                        strength = (strength + 8).min(32);
                    }
                }
                self.contrast = self.contrast.max(strength);
                self.related |= affinity >= 30 || strength > 0;
                let gap = target.display_length.abs_diff(self.display_length).min(8) as u32;
                25 + affinity.min(120)
                    + if target.row.level == self.row.level {
                        20
                    } else {
                        0
                    }
                    + (24 - 3 * gap)
            })
            .max()
            .unwrap_or(1);
    }
}

fn similar_spelling(first: &str, second: &str) -> bool {
    let (a, b) = if first.len() <= second.len() {
        (first.as_bytes(), second.as_bytes())
    } else {
        (second.as_bytes(), first.as_bytes())
    };
    if a.len() < 3 || b.len() - a.len() > 1 || !a.is_ascii() || !b.is_ascii() {
        return false;
    }
    let i = a
        .iter()
        .zip(b)
        .take_while(|(x, y)| x.eq_ignore_ascii_case(y))
        .count();
    if a.len() < b.len() {
        return a[i..].eq_ignore_ascii_case(&b[i + 1..]);
    }
    i < a.len()
        && (a[i + 1..].eq_ignore_ascii_case(&b[i + 1..])
            || (i + 1 < a.len()
                && a[i].eq_ignore_ascii_case(&b[i + 1])
                && a[i + 1].eq_ignore_ascii_case(&b[i])
                && a[i + 2..].eq_ignore_ascii_case(&b[i + 2..])))
}

// Attested modern readings of bare prompts that the active dictionary leaves
// untranslated or labels more narrowly. These are exclusions only: they do
// not establish an aligned reading or add a selectable answer.
fn reviewed_alternate_meaning(spellings: &[String], definition: &str) -> bool {
    spellings.iter().any(|spelling| {
        let labels = match key_v1(spelling).as_str() {
            // I told them to stop. I can tell that he is worried.
            "tell" => "命令；下令；看出",
            // It's time to go. These colours go well together.
            "go" => "离开；出发；匹配；相符；相配",
            "class" => "课程",
            // The channel shows movies on Friday nights.
            "show" => "播出；播放",
            // See a film. I can see it in my mind.
            "see" => "观看；想象",
            // The station runs an ad. The school runs a summer camp.
            "run" => "播出；播放；举办；举行；驱动；经过；路过",
            // The court held that the clause was invalid.
            "hold" => "认为；觉得",
            // She looked at the photograph for a long time.
            "look" => "注视",
            // She sent him a short note.
            "note" => "信；信函",
            // The lower orders were denied access to education.
            "order" => "社会阶层",
            "stand" | "plant" => "放；放置；安置；安放；摆放",
            "leave" => "使；让；导致；交给；放置；安置",
            // The station carries the show. She carries herself well.
            "carry" => "播放；播出；表现；举止",
            "cover" => "播放；播出",
            // Give a party, a concert or a broadcast. Give someone a fright.
            "give" => "举办；举行；播放；播出；使；导致",
            // She keeps a small hotel. The fence kept them from leaving.
            "keep" => "经营；管理；阻止",
            // A school form (UK). Reach me the book.
            "form" => "班级；一班学生；年级",
            "reach" => "递给；交给；递交",
            // We need to book. In informal US English book can mean
            // leave in a hurry, even without an object.
            "book" => "离开；出发；迅速离开",
            // A wall faced with stone. They acted surprised.
            "face" => "覆盖；覆以",
            "act" => "显得；看起来",
            // Turn a profit. Play it cool.
            "turn" => "赚得；赚取",
            "play" => "表现；举止",
            _ => return false,
        };
        // A substring can be negated ("不离开") or merely describe another
        // sense. Only a complete gloss alternative attests this reading.
        !atoms(labels).is_disjoint(&atoms(definition))
    })
}

fn option_cost(row: &Row) -> usize {
    // Separator, full-width colon, spelling and definition in the single-choice explanation.
    row.spelling.chars().count() + row.definition.chars().count() + 2
}
// Count distinct compatibility comparisons, not repeated traversal of the same
// conflicting pair. This covers every pair in a 256-row window. A much larger
// local list is still bounded even when its synonyms form no legal triple.
#[derive(Default)]
struct PairChecks {
    tested: HashMap<(usize, usize), bool>,
    exhausted: bool,
}
impl PairChecks {
    fn compatible(&mut self, rows: &[Ranked<'_>], a: usize, b: usize) -> bool {
        if a == b {
            return false;
        }
        let pair = (a.min(b), a.max(b));
        if let Some(answer) = self.tested.get(&pair) {
            return *answer;
        }
        if self.tested.len() >= 32768 {
            self.exhausted = true;
            return false;
        }
        let valid = rows[a].compatible(&rows[b]);
        self.tested.insert(pair, valid);
        valid
    }
}

fn display_length(row: &Row, reverse: bool) -> usize {
    let text = if reverse {
        &row.spelling
    } else {
        &row.definition
    };
    text.nfkc().filter(|c| c.is_alphanumeric()).count()
}

#[derive(Clone, Copy)]
struct LengthProfile {
    low: usize,
    high: usize,
}

impl LengthProfile {
    fn from_values(lengths: impl Iterator<Item = usize>) -> Self {
        lengths.fold(
            Self {
                low: usize::MAX,
                high: 0,
            },
            |bounds, n| Self {
                low: bounds.low.min(n),
                high: bounds.high.max(n),
            },
        )
    }

    fn strong_hint(self, other: Self) -> bool {
        let separated =
            |long: usize, short: usize| long >= short.saturating_add(2) && long * 2 >= short * 3;
        separated(self.low, other.high) || separated(other.low, self.high)
    }
}

// Vary which safe shapes get a preference. Always straddling the answer
// exposes the middle ranks. A draw without a preference still rejects a
// strong hint whenever a safe, equally local combination exists.
#[derive(Clone, Copy)]
enum LengthGoal {
    Uniform,
    Short,
    NotLongest,
    Multi(u8),
    Any,
}

impl LengthGoal {
    fn for_draw(seed: Uuid, reverse: bool, multi: bool) -> Self {
        if multi {
            return Self::Multi(seed.as_bytes()[15] % 3);
        }
        match seed.as_bytes()[15] % 8 {
            0 => Self::Short,
            1..=3 => Self::Uniform,
            4..=5 => Self::NotLongest,
            6 if reverse => Self::NotLongest,
            _ => Self::Any,
        }
    }

    fn penalty(self, correct: LengthProfile, wrong: LengthProfile) -> u8 {
        match self {
            Self::Uniform => u8::from(wrong.low != correct.low || wrong.high != correct.high),
            Self::Short => u8::from(wrong.low <= correct.high),
            Self::NotLongest => u8::from(wrong.high < correct.low),
            Self::Multi(preferred) => {
                // With two wrong answers, a strict enclosure gives away the
                // middle k just as strict separation gives away either end.
                // If every set reveals a rank, vary which rank wins the tie.
                let rank = if wrong.high < correct.low {
                    0
                } else if wrong.low < correct.low && wrong.high > correct.high {
                    1
                } else if wrong.low > correct.high {
                    2
                } else {
                    return 0;
                };
                1 + u8::from(rank != preferred)
            }
            Self::Any => 0,
        }
    }
}

// Count only contrasts participating in complete, safe sets. A single
// contrast gets a preference on one in four draws, never on every draw.
fn prefer_contrast(available: u32, random: u8) -> bool {
    match available {
        0 => false,
        1 => random.is_multiple_of(4),
        2 => random.is_multiple_of(2),
        _ => random % 4 != 3,
    }
}

#[derive(Default)]
struct SetSample<Priority = (bool, u8)> {
    priority: Option<Priority>,
    count: usize,
    weight: u32,
    choice: Vec<usize>,
}

impl<Priority: Copy + Ord> SetSample<Priority> {
    fn offer(&mut self, set: &[usize], priority: Priority, weight: u32, rng: &mut StdRng) {
        if self.priority.is_some_and(|best| priority > best) {
            return;
        }
        if self.priority != Some(priority) {
            self.priority = Some(priority);
            self.weight = 0;
            self.count = 0;
        }
        self.count += 1;
        self.weight += weight;
        if self.weight == weight || rng.random_range(0..self.weight) < weight {
            self.choice.clear();
            self.choice.extend_from_slice(set);
        }
    }
}

struct Combinations<'a> {
    rows: &'a [Ranked<'a>],
    count: usize,
    checks: PairChecks,
    visits_left: usize,
}

impl<'a> Combinations<'a> {
    fn new(rows: &'a [Ranked<'a>], count: usize) -> Self {
        Self {
            rows,
            count,
            checks: PairChecks::default(),
            visits_left: usize::MAX,
        }
    }

    // Short-circuit on a witness during admission. Only the bounded final
    // shortlist is searched for a better combination.
    fn visit(
        &mut self,
        min_local: usize,
        chosen: &mut Vec<usize>,
        from: usize,
        space: usize,
        accept: &mut impl FnMut(&[usize]) -> bool,
    ) -> bool {
        if min_local > self.count - chosen.len() {
            return false;
        }
        if chosen.len() == self.count {
            return accept(chosen);
        }
        for i in from..self.rows.len() {
            let candidate = &self.rows[i];
            if self.checks.exhausted
                || self.visits_left == 0
                || self.rows.len() - i < self.count - chosen.len()
                || (!candidate.local && min_local > 0)
            {
                break;
            }
            self.visits_left -= 1;
            let cost = if self.count == 3 {
                option_cost(candidate.row)
            } else {
                0
            };
            if cost > space
                || !chosen
                    .iter()
                    .all(|&j| self.checks.compatible(self.rows, j, i))
            {
                continue;
            }
            chosen.push(i);
            if self.visit(
                min_local.saturating_sub(usize::from(candidate.local)),
                chosen,
                i + 1,
                space - cost,
                accept,
            ) {
                return true;
            }
            chosen.pop();
        }
        false
    }

    // A better set must contain at least one row that breaks the original
    // separation. Start with that row, so a long tail of same-side triples
    // cannot consume the search budget. Keep the original set on exhaustion.
    fn avoid_hint(
        &mut self,
        witness: &mut Vec<usize>,
        local: usize,
        space: usize,
        correct: LengthProfile,
    ) {
        let rows = self.rows;
        let lengths =
            |set: &[usize]| LengthProfile::from_values(set.iter().map(|&i| rows[i].display_length));
        let wrong = lengths(witness);
        if !correct.strong_hint(wrong) {
            return;
        }
        // In addition to the shared pair cache limit, bound repeated visits
        // even when every candidate conflicts or exceeds the remaining space.
        self.visits_left = 32_768;
        for (i, row) in rows.iter().enumerate() {
            if self.checks.exhausted || self.visits_left == 0 || (!row.local && local == self.count)
            {
                break;
            }
            if correct.strong_hint(LengthProfile {
                low: wrong.low.min(row.display_length),
                high: wrong.high.max(row.display_length),
            }) {
                continue;
            }
            let cost = if self.count == 3 {
                option_cost(row.row)
            } else {
                0
            };
            let mut candidate = vec![i];
            if cost <= space
                && self.visit(
                    local.saturating_sub(usize::from(row.local)),
                    &mut candidate,
                    0,
                    space - cost,
                    &mut |set| !correct.strong_hint(lengths(set)),
                )
            {
                *witness = candidate;
                break;
            }
        }
    }

    fn sample(
        &mut self,
        local: usize,
        space: usize,
        correct: LengthProfile,
        goal: LengthGoal,
        seed: Uuid,
        weights: &HashMap<super::dto::QuestionSource, u32>,
    ) -> Option<(Vec<usize>, bool)> {
        let rows = self.rows;
        // Admission caps the two origins at 12 each, so the bitset covers
        // every candidate and a full enumeration has at most C(24, 3) sets.
        debug_assert!(rows.len() <= 24);
        let weights: Vec<_> = rows
            .iter()
            .map(|row| {
                let factor = weights.get(&row.row.source).copied().unwrap_or(1);
                // A set's additive, bounded weights keep a high-ranking row
                // from dominating every combination that contains it.
                64 + row.score.min(160) / 4 + factor.saturating_sub(1).min(36) * 2
            })
            .collect();
        let mut rng = StdRng::from_seed(
            Sha256::new()
                .chain_update(b"list-choice-combination")
                .chain_update(seed.as_bytes())
                .finalize()
                .into(),
        );
        // Sample the wider safe tier independently. It is used only when
        // the soft preference would leave less than a shortlist of sets.
        let mut wider_rng = StdRng::from_seed(
            Sha256::new()
                .chain_update(b"list-choice-diversity")
                .chain_update(seed.as_bytes())
                .finalize()
                .into(),
        );
        let mut wider = SetSample::default();
        let mut peers = SetSample::default();
        let mut neutral = SetSample::default();
        let mut contrast = SetSample::default();
        let mut viable_related = 0u32;
        let ceiling = if rows.iter().filter(|row| row.contrast >= 7).count() >= 6 {
            rows.iter()
                .map(|row| row.contrast)
                .max()
                .unwrap_or_default()
                .saturating_sub(3)
                .clamp(8, 16)
        } else {
            16
        };
        self.visit(local, &mut Vec::new(), 0, space, &mut |set| {
            let wrong = LengthProfile::from_values(set.iter().map(|&i| rows[i].display_length));
            let priority = (correct.strong_hint(wrong), goal.penalty(correct, wrong));
            let weight = set.iter().map(|&i| weights[i]).sum();
            neutral.offer(set, priority, weight, &mut rng);
            if !priority.0 {
                // Prefer two peers in a three-distractor set, one in a
                // two-distractor set. The last slot can vary even when the
                // best pair is scarce. The shape preference is soft here.
                let mut strength = [0u8; 3];
                for (slot, &i) in set.iter().enumerate() {
                    strength[slot] = rows[i].contrast.min(ceiling);
                }
                strength.sort_unstable_by(|a, b| b.cmp(a));
                if strength[0] > 0 {
                    let required = set.len() - 1;
                    let cost = 32 - strength[..required].iter().sum::<u8>();
                    let spare = set
                        .iter()
                        .filter(|&&index| rows[index].contrast.min(ceiling) == strength[required])
                        .map(|&index| rows[index].spare)
                        .max()
                        .unwrap_or_default();
                    let shape = if priority.1 == 0 { 2 } else { 1 };
                    peers.offer(
                        set,
                        (strength[required - 1] == 0, cost, std::cmp::Reverse(spare)),
                        weight * shape,
                        &mut rng,
                    );
                }
                let related = set
                    .iter()
                    .filter(|&&i| rows[i].related)
                    .fold(0u32, |mask, &i| mask | (1u32 << i));
                // A multi-select rank clue is still a priority even in the
                // wider tier. For singles retain length as a soft bonus.
                let penalty = if set.len() == 2 { priority.1 } else { 0 };
                let shape_bonus = if priority.1 == 0 { 2 } else { 1 };
                let affinity_bonus = 1 + related.count_ones().min(2);
                wider.offer(
                    set,
                    (false, penalty),
                    weight * shape_bonus * affinity_bonus,
                    &mut wider_rng,
                );
                if related != 0 {
                    viable_related |= related;
                    // Prefer two distinct contrasts when a single-choice
                    // question can support them, with a capped set bonus.
                    let bonus = if related.count_ones() >= 2 && set.len() == 3 {
                        3
                    } else {
                        1
                    };
                    contrast.offer(set, priority, weight * bonus, &mut rng);
                }
            }
            false
        });
        if peers.count > 0 {
            return Some((peers.choice, false));
        }
        let best = if prefer_contrast(viable_related.count_ones(), seed.as_bytes()[14]) {
            contrast
        } else {
            neutral
        };
        // If too few safe sets exist overall, relax only a restrictive
        // length preference. Never discard the sole feasible witness.
        let sparse = best.count < 12 && wider.count > best.count;
        if sparse && (wider.count >= 12 || best.count == 1) {
            return Some((wider.choice, false));
        }
        best.priority.map(|priority| (best.choice, priority.0))
    }
}

// Establish that at least one full set survives before trimming the model input.
// First find the maximum number of local entries. Reserve a witness for that
// set, then admit only alternatives that can actually participate in it.
fn feasible<'a>(
    rows: Vec<Ranked<'a>>,
    count: usize,
    space: usize,
    length: Option<LengthProfile>,
) -> Option<(Vec<Ranked<'a>>, usize)> {
    let mut witness = Vec::new();
    let local = rows.iter().take_while(|r| r.local).count().min(count);
    let mut search = Combinations::new(&rows, count);
    let maximum = (0..=local)
        .rev()
        .find(|&k| search.visit(k, &mut witness, 0, space, &mut |_| true))?;
    if let Some(correct) = length {
        search.avoid_hint(&mut witness, maximum, space, correct);
    }
    let mut seen = HashSet::new();
    let mut quota = [12usize; 2];
    for &i in &witness {
        seen.insert(rows[i].row.source.entry_id);
        quota[usize::from(rows[i].local)] -= 1;
    }
    // Preserve candidates on both sides of the positive lengths before the
    // weighted shortlist is trimmed. They still require a compatible set.
    if let Some(length) = length {
        for local in [true, false] {
            for (pivot, long) in [(length.high, true), (length.low, false)] {
                let i = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.local == local && !seen.contains(&r.row.source.entry_id))
                    .filter(|(_, r)| count != 3 || option_cost(r.row) <= space)
                    .min_by_key(|(_, r)| {
                        let n = r.display_length;
                        (
                            if long { n < pivot } else { n > pivot },
                            n.abs_diff(pivot),
                            std::cmp::Reverse(r.spare),
                        )
                    })
                    .map(|(i, _)| i);
                if let Some(i) = i {
                    witness.push(i);
                    seen.insert(rows[i].row.source.entry_id);
                    quota[usize::from(local)] -= 1;
                }
            }
        }
    }
    // After reserving a complete set and the two length pivots, keep
    // alternatives with a visible contrast even when level/length would
    // otherwise fill the quota. Leave room for the ordinary weighted pool.
    let mut reserved = [0usize; 2];
    for (i, r) in rows.iter().enumerate() {
        let side = usize::from(r.local);
        if r.related
            && reserved[side] < 4
            && quota[side] > 0
            && (count != 3 || option_cost(r.row) <= space)
            && seen.insert(r.row.source.entry_id)
        {
            witness.push(i);
            quota[side] -= 1;
            reserved[side] += 1;
        }
    }
    for local in [true, false] {
        let side = usize::from(local);
        while quota[side] > 0 {
            let Some((index, row)) = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.local == local && row.spare != 0)
                .filter(|(_, row)| !seen.contains(&row.row.source.entry_id))
                .filter(|(_, row)| count != 3 || option_cost(row.row) <= space)
                .max_by_key(|(_, row)| row.spare)
            else {
                break;
            };
            witness.push(index);
            seen.insert(row.row.source.entry_id);
            quota[side] -= 1;
        }
    }
    let short: Vec<_> = rows
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| {
            if witness.contains(&i) {
                return Some(r);
            }
            let remaining = &mut quota[usize::from(r.local)];
            if *remaining == 0 || !seen.insert(r.row.source.entry_id) {
                return None;
            }
            *remaining -= 1;
            Some(r)
        })
        .collect();
    let mut search = Combinations::new(&short, count);
    let mut viable = HashSet::new();
    for (i, r) in short.iter().enumerate() {
        if r.local || viable.contains(&i) {
            continue;
        }
        let cost = if count == 3 { option_cost(r.row) } else { 0 };
        let mut indexes = vec![i];
        if cost <= space && search.visit(maximum, &mut indexes, 0, space - cost, &mut |_| true) {
            viable.extend(indexes);
        }
    }
    Some((
        short
            .into_iter()
            .enumerate()
            .filter_map(|(i, r)| (r.local || viable.contains(&i)).then_some(r))
            .collect(),
        maximum,
    ))
}

impl Pool {
    pub(crate) async fn for_sources(
        tx: &mut Tx<'_>,
        sources: &[LearningSource],
        ctx: &LearningContext,
    ) -> Result<Self, AppError> {
        let lists: HashSet<_> = sources.iter().map(|s| s.wordlist_id).collect();
        let mut pool = Self::load(tx, lists.into_iter().collect(), ctx).await?;
        if !pool.selections.is_empty() {
            let mut seen = HashMap::new();
            let dialect = if ctx.english_variant == "BrE" {
                crate::lexicon::dto::Dialect::Uk
            } else {
                crate::lexicon::dto::Dialect::Us
            };
            for s in sources {
                let key = (s.wordlist_id, s.entry_id);
                if let Some(selection) = pool.selections.get(&key)
                    && selection.definition_ids.len() > 1
                {
                    use crate::learning_tasks::question::structured::english_glosses;
                    let picked:Vec<_>=s.content.meanings.pos.iter().flat_map(|p|&p.senses).filter(|sense|sense.definitions.iter().any(|d|matches!(d,crate::lexicon::dto::WordDefinitionV3::ZhDefinition{id,..} if selection.definition_ids.contains(id)))).collect();
                    if picked.iter().any(|a| {
                        picked.iter().any(|b| {
                            a.id != b.id
                                && (!english_glosses(a, dialect)
                                    .is_disjoint(&english_glosses(b, dialect))
                                    || a.relations.iter().any(|rel| {
                                        rel.relation == "synonym"
                                            && rel.bound_target() == Some((s.entry_id, b.id))
                                    }))
                        })
                    }) {
                        pool.overlapping.insert(key);
                    }
                }
                if let Some(other) = seen.insert(s.entry_id, s.wordlist_id)
                    && s.wordlist_id != other
                    && pool.selections.get(&(other, s.entry_id))
                        != pool.selections.get(&(s.wordlist_id, s.entry_id))
                {
                    pool.ambiguous.insert(s.entry_id);
                }
            }
        }
        Ok(pool)
    }
    async fn load(
        tx: &mut Tx<'_>,
        lists: Vec<Uuid>,
        ctx: &LearningContext,
    ) -> Result<Self, AppError> {
        let mut pool = Self::default();
        // Bound test copies are pinned to their original release and policy.
        let members:Vec<Membership>=sqlx::query_as(
        "SELECT wordlist_id, entry_id, meaning_selection FROM wordlist_items i
         WHERE wordlist_id=ANY($1) AND entry_id IS NOT NULL
         AND nullif(current_setting('tsz.practice_run',true),'') IS NULL
         AND EXISTS (SELECT FROM wordlist_items x WHERE x.wordlist_id=i.wordlist_id AND x.meaning_selection IS NOT NULL)
         ORDER BY wordlist_id,position")
        .bind(lists).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        for (list, entry, selection) in members {
            pool.members.insert((list, entry));
            if let Some(Json(mut s)) = selection {
                s.definition_ids.sort_unstable();
                pool.selections.insert((list, entry), s);
            }
        }
        let mut ids: Vec<_> = pool.members.iter().map(|k| k.1).collect();
        ids.sort_unstable();
        ids.dedup();
        if !ids.is_empty() {
            sqlx::query(
                "SELECT id FROM dictionary.datasets WHERE status='active' ORDER BY id FOR SHARE",
            )
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
            pool.extend(tx, &ids, ctx).await?;
        }
        Ok(pool)
    }
    async fn extend(
        &mut self,
        tx: &mut Tx<'_>,
        ids: &[Uuid],
        ctx: &LearningContext,
    ) -> Result<(), AppError> {
        use crate::lexicon::published::{LearningSourceUse, read_learning_in};
        source::validate_context(&ctx.cefr_level, &ctx.english_variant)?;
        for chunk in ids.chunks(64) {
            let publications = read_learning_in(tx, chunk).await?;
            let mut allowed: Vec<_> = publications
                .values()
                .filter(|p| LearningSourceUse::NewQuestion.accepts(p))
                .collect();
            allowed.sort_by_key(|p| p.entry_id);
            let pubs: Vec<_> = allowed.iter().map(|p| p.publication_id).collect();
            self.equivalents
                .extend(source::sense_equivalents(tx, &pubs).await?);
            let rows = if let Some(scope) = &mut self.skill_scope {
                for p in &allowed {
                    scope.include(p.entry_id, &p.question_content(Some(&ctx.english_variant))?);
                }
                source::skill_documents(allowed, &ctx.cefr_level, &ctx.english_variant)?
            } else {
                source::project_documents(
                    allowed,
                    &ctx.cefr_level,
                    &ctx.english_variant,
                    &HashSet::new(),
                )?
            }
            .regular;
            let groups = rows
                .iter()
                .filter(|r| !self.evidence.contains_key(&r.accepted_spellings))
                .map(|r| r.accepted_spellings.clone())
                .collect();
            self.evidence
                .extend(Evidence::load_groups(tx, groups).await?);
            for row in rows.into_iter().filter(|r| r.teaching_eligible) {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    self.synonyms.entry(row.source.entry_id)
                {
                    slot.insert(source::published_synonyms(
                        publications.get(&row.source.entry_id),
                    )?);
                }
                if let Some(evidence) = self.evidence.get(&row.accepted_spellings) {
                    let fields = self
                        .spelling_fields
                        .entry((
                            row.source.publication_id,
                            row.source.pos_id,
                            row.source.form_id,
                        ))
                        .or_insert_with(|| {
                            let mut union = Fields::default();
                            for term in evidence.spelling_cues(&row.part_of_speech) {
                                union.include(Fields::for_text(&row.part_of_speech, term));
                            }
                            union
                        });
                    let terms = self
                        .equivalents
                        .get(&(row.source.publication_id, row.source.sense_id))
                        .map_or(&[][..], Vec::as_slice);
                    if evidence.explicit_sense(&row, terms).is_some() {
                        fields.include(Fields::for_label(&row));
                    }
                }
                self.rows.push(row);
            }
        }
        Ok(())
    }
    pub(crate) fn applies(&self, c: &Candidate) -> bool {
        c.entry_id.is_some_and(|id| {
            self.ambiguous.contains(&id)
                || self.selections.contains_key(&(c.source_wordlist_id, id))
        })
    }
    fn rank<'a>(&'a self, r: &'a Row, list: Uuid) -> Option<Ranked<'a>> {
        let evidence = self.evidence.get(&r.accepted_spellings)?;
        let terms = self
            .equivalents
            .get(&(r.source.publication_id, r.source.sense_id))
            .map_or(&[][..], Vec::as_slice);
        let context = evidence.choice_context(r, terms)?;
        Some(Ranked {
            row: r,
            evidence,
            context,
            terms,
            synonyms: self.synonyms.get(&r.source.entry_id)?,
            local: self.members.contains(&(list, r.source.entry_id)),
            score: 1,
            display_length: 0,
            related: false,
            label: Fields::for_label(r),
            spelling: self
                .spelling_fields
                .get(&(r.source.publication_id, r.source.pos_id, r.source.form_id))
                .copied()
                .unwrap_or_default(),
            contrast: 0,
            topics: Topics::for_row(r),
            spare: 0,
        })
    }
    fn select(
        &self,
        key: Key,
        positive: &[Row],
        reverse: bool,
        seed: Uuid,
        extras: bool,
        weights: &HashMap<super::dto::QuestionSource, u32>,
    ) -> Result<Draw, &'static str> {
        let n = if positive.len() > 1 { 2usize } else { 3 };
        let good: Vec<_> = positive
            .iter()
            .filter_map(|r| self.rank(r, key.0))
            .map(|mut r| {
                r.display_length = display_length(r.row, reverse);
                r
            })
            .collect();
        if good.len() != positive.len() {
            return Err("evidence_incomplete");
        }
        let mut readings = Vec::new();
        for (i, r) in good.iter().enumerate() {
            for other in &good[..i] {
                if r.evidence
                    .overlaps_positive(r.row, r.terms, other.row, other.terms)
                    || other
                        .evidence
                        .overlaps_positive(other.row, other.terms, r.row, r.terms)
                {
                    return Err("overlapping_correct_options");
                }
                if r.terms.iter().any(|term| {
                    other
                        .terms
                        .iter()
                        .chain([&other.row.definition])
                        .any(|d| reviewed_term_overlaps(term, d))
                }) || other
                    .terms
                    .iter()
                    .any(|term| reviewed_term_overlaps(term, &r.row.definition))
                {
                    return Err("evidence_incomplete");
                }
            }
            let id = r
                .evidence
                .explicit_sense(r.row, r.terms)
                .ok_or("evidence_incomplete")?;
            if readings.contains(&id) {
                return Err("evidence_incomplete");
            }
            readings.push(id);
        }
        let mut options = Vec::new();
        for row in &self.rows {
            let id = row.source.entry_id;
            let local = self.members.contains(&(key.0, id));
            if id == key.1
                || (!local && (!extras || !self.extras_ids.contains(&id)))
                || !good
                    .iter()
                    .any(|p| p.row.part_of_speech == row.part_of_speech)
            {
                continue;
            }
            if let Some(s) = self.selections.get(&(key.0, id))
                && (s.publication_id != row.source.publication_id
                    || !s.definition_ids.contains(&row.source.definition_id))
            {
                continue;
            }
            let Some(mut r) = self.rank(row, key.0) else {
                continue;
            };
            if r.evidence.ambiguous_choice(row, r.terms) {
                continue;
            }
            r.display_length = display_length(row, reverse);
            r.rank_score(&good, reverse);
            options.push(r);
        }
        options.sort_by(|a, b| {
            b.local
                .cmp(&a.local)
                .then(b.contrast.cmp(&a.contrast))
                .then(b.score.cmp(&a.score))
                .then_with(|| a.row.candidate_ref.cmp(&b.row.candidate_ref))
        });
        options.retain(|r| good.iter().all(|p| p.compatible(r)));
        if !seed.is_nil() && !self.prepare && !self.use_rank_cache {
            let mut lottery = StdRng::from_seed(
                Sha256::new()
                    .chain_update(b"list-choice-spare")
                    .chain_update(seed.as_bytes())
                    .finalize()
                    .into(),
            );
            // The spare slot samples distinct visible alternatives. One
            // English headword can have multiple Chinese readings, but
            // must not get multiple tickets when only the word is shown.
            let mut distinct = HashSet::new();
            let mut slots = [0; 2];
            for row in &mut options {
                let count = &mut slots[usize::from(row.local)];
                let visible = if reverse {
                    &row.row.spelling
                } else {
                    &row.row.definition
                };
                if *count >= 128 || !distinct.insert(visible) {
                    continue;
                }
                *count += 1;
                row.spare = lottery.random();
            }
        }
        let space = if n == 3 {
            2001usize
                .checked_sub(option_cost(&positive[0]))
                .ok_or("target_ineligible")?
        } else {
            0
        };
        let lengths = LengthProfile::from_values(good.iter().map(|r| r.display_length));
        let (choices, max_local) =
            feasible(options, n, space, Some(lengths)).ok_or("insufficient_distractors")?;
        let shortlist = choices
            .iter()
            .filter(|c| !c.local)
            .map(|c| c.row.clone())
            .collect();
        let mut goal = LengthGoal::for_draw(seed, reverse, n == 2);
        // In the long tail of English spellings, an all-equal draw is often
        // impossible. Use those draws to avoid a unique longest answer.
        if reverse && matches!(goal, LengthGoal::Uniform) {
            let shorter = choices
                .iter()
                .filter(|r| r.display_length < lengths.low)
                .count();
            if 4 * shorter >= 3 * choices.len() {
                goal = LengthGoal::NotLongest;
            }
        }
        let (chosen, strong_length_hint) = Combinations::new(&choices, n)
            .sample(max_local, space, lengths, goal, seed, weights)
            .ok_or("insufficient_distractors")?;
        let mut strengths = [0u8; 3];
        for (slot, &index) in chosen.iter().enumerate() {
            strengths[slot] = choices[index].contrast;
        }
        strengths.sort_unstable_by(|a, b| b.cmp(a));
        let coverage = strengths[..n - 1]
            .iter()
            .map(|&score| u32::from(score.min(16)))
            .sum();
        Ok(Draw {
            selected: chosen.into_iter().map(|i| choices[i].row.clone()).collect(),
            shortlist,
            needed: n - max_local,
            coverage,
            seek_contrast: strengths[n - 2] < 13
                && (reverse
                    || good.iter().any(|p| {
                        !p.label.is_empty()
                            || !p.spelling.is_empty()
                            || p.context.has_named_contrast()
                    })),
            strong_length_hint,
        })
    }

    // Fetch a bounded page, then continue past entries that did not project
    // or failed semantic checks. IDs are excluded, not skipped by an offset.
    async fn supplement(
        &mut self,
        tx: &mut Tx<'_>,
        ctx: &LearningContext,
        pos: &str,
    ) -> Result<bool, AppError> {
        let pages = self.extras.entry(pos.to_owned()).or_default();
        if *pages >= 4 {
            return Ok(false);
        }
        let known: Vec<_> = self
            .members
            .iter()
            .map(|(_, id)| *id)
            .chain(self.extras_ids.iter().copied())
            .collect();
        let ids:Vec<Uuid>=sqlx::query_scalar(
        "SELECT DISTINCT c.entry_id FROM learning_source.next_choice_candidates c
        JOIN learning_source.current_publications p ON p.publication_id=c.publication_id AND p.entry_id=c.entry_id
        WHERE c.answer_profile=$1 AND c.level = ANY(public.cefr_levels_through($2)) AND c.part_of_speech=$3 AND p.is_next AND p.teaching_eligible
        AND NOT (c.entry_id=ANY($4))
        AND ($5 OR EXISTS (SELECT FROM dictionary.entry_contents d JOIN dictionary.datasets ds ON ds.id=d.dataset_id
              WHERE ds.status='active' AND d.normalized_term=lexicon.question_candidate_key_v1(c.spelling)))
        ORDER BY c.entry_id LIMIT 64")
        .bind(&ctx.english_variant).bind(&ctx.cefr_level).bind(pos).bind(known).bind(*pages==0)
        .fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        *pages = if ids.len() < 64 { 4 } else { *pages + 1 };
        self.extras_ids.extend(ids.iter().copied());
        self.extend(tx, &ids, ctx).await?;
        Ok(!ids.is_empty())
    }
}

struct Draw {
    selected: Vec<Row>,
    shortlist: Vec<Row>,
    needed: usize,
    coverage: u32,
    seek_contrast: bool,
    strong_length_hint: bool,
}

// A failed check is a supply reason, never permission to use an unchecked
// definition or to silently drop a correct meaning.
#[derive(Clone, Copy)]
pub(crate) enum Direction {
    Multi,
    Meaning,
    Spelling,
}
struct Target {
    key: Key,
    publication: Uuid,
    sense: Uuid,
    membership: Uuid,
    direction: Direction,
}
impl Pool {
    fn positives(&self, t: &Target) -> Result<Vec<Row>, &'static str> {
        let s = self.selections.get(&t.key).ok_or("target_ineligible")?;
        if s.publication_id != t.publication || self.ambiguous.contains(&t.key.1) {
            return Err("target_ineligible");
        }
        let many = matches!(t.direction, Direction::Multi);
        if s.definition_ids.is_empty()
            || !self.rows.iter().any(|r| {
                r.source.entry_id == t.key.1
                    && r.source.sense_id == t.sense
                    && s.definition_ids.contains(&r.source.definition_id)
            })
        {
            return Err("unselected_meaning");
        }
        if many && self.overlapping.contains(&t.key) {
            return Err("overlapping_correct_options");
        }
        if many && s.definition_ids.len() < 2 {
            return Err("insufficient_correct_options");
        }
        let mut rows = Vec::new();
        for id in &s.definition_ids {
            let row = self.rows.iter().find(|r| {
                r.source.entry_id == t.key.1
                    && r.source.publication_id == t.publication
                    && r.source.definition_id == *id
                    && (many || r.source.sense_id == t.sense)
            });
            match row {
                Some(r) => rows.push(r.clone()),
                None if many => return Err("target_ineligible"),
                None => {}
            }
        }
        let Some(base) = rows.iter().find(|r| r.source.sense_id == t.sense) else {
            return Err("target_ineligible");
        };
        if rows.iter().any(|r| r.spelling != base.spelling) {
            return Err("target_ineligible");
        }
        Ok(rows)
    }
    async fn assemble(
        &mut self,
        tx: &mut Tx<'_>,
        t: &Target,
        ctx: &LearningContext,
        seed: Uuid,
        answer: &mut AnswerSnapshot,
    ) -> Result<Result<Row, &'static str>, AppError> {
        let positive = match self.positives(t) {
            Ok(rows) => rows,
            Err(e) => return Ok(Err(e)),
        };
        let main = positive
            .iter()
            .find(|r| r.source.sense_id == t.sense)
            .unwrap()
            .clone();
        let many = matches!(t.direction, Direction::Multi);
        let reverse = matches!(t.direction, Direction::Spelling);
        let plain = HashMap::new();
        let mut draw = self.select(t.key, &positive, reverse, seed, false, &plain);
        if matches!(draw, Err("insufficient_distractors")) {
            let positions: BTreeSet<_> =
                positive.iter().map(|p| p.part_of_speech.as_str()).collect();
            draw = self.select(t.key, &positive, reverse, seed, true, &plain);
            while matches!(draw, Err("insufficient_distractors")) {
                let mut progressed = false;
                for pos in &positions {
                    progressed |= self.supplement(tx, ctx, pos).await?;
                }
                if !progressed {
                    break;
                }
                draw = self.select(t.key, &positive, reverse, seed, true, &plain);
            }
        }
        // Do not stop at the first ID window merely because a set fits.
        // Probe one further page for a missing peer. A safe set can
        // improve the number of wordlist entries or its peer coverage.
        // Only a strong hint warrants exhausting the original page budget.
        if let Ok(mut current) = draw {
            if current.needed > 0 && (current.strong_length_hint || current.seek_contrast) {
                let positions: BTreeSet<_> =
                    positive.iter().map(|p| p.part_of_speech.as_str()).collect();
                loop {
                    let mut progressed = false;
                    for pos in &positions {
                        progressed |= self.supplement(tx, ctx, pos).await?;
                    }
                    if !progressed {
                        break;
                    }
                    if let Ok(new) = self.select(t.key, &positive, reverse, seed, true, &plain)
                        && new.needed <= current.needed
                        && !new.strong_length_hint
                        && (current.strong_length_hint
                            || new.needed < current.needed
                            || new.coverage > current.coverage)
                    {
                        current = new;
                    }
                    if !current.strong_length_hint {
                        break;
                    }
                }
            }
            draw = Ok(current);
        }
        let mut draw = match draw {
            Ok(draw) => draw,
            Err(reason) => return Ok(Err(reason)),
        };
        if draw.needed > 0
            && draw.shortlist.len() > draw.needed
            && (self.prepare || self.use_rank_cache)
        {
            let candidates: Vec<_> = draw.shortlist.iter().collect();
            let weights = self
                .queue
                .ranking(
                    tx,
                    &positive,
                    &candidates,
                    &ctx.cefr_level,
                    reverse,
                    self.prepare,
                )
                .await?;
            if !weights.is_empty()
                && !seed.is_nil()
                && let Ok(fresh) = self.select(t.key, &positive, reverse, seed, true, &weights)
            {
                draw = fresh;
            }
        }
        let wrong = draw.selected;
        if many {
            let options = positive
                .iter()
                .chain(&wrong)
                .enumerate()
                .map(|(i, r)| MultiSelectOption {
                    option_id: i.to_string(),
                    definition: r.definition.clone(),
                    source: r.source.clone(),
                    correct: i < positive.len(),
                })
                .collect();
            answer.multi_select = Some(MultiSelectSnapshot {
                list_scoped: true,
                structure_id: t.membership,
                prompt: main.spelling.clone(),
                highlight_start: 0,
                highlight_end: main.spelling.chars().count(),
                options,
                evidence: None,
            });
        } else {
            let options: Vec<_> = positive
                .iter()
                .chain(&wrong)
                .enumerate()
                .map(|(i, r)| BankQuestionOption {
                    option_id: ["A", "B", "C", "D"][i].into(),
                    candidate: r.clone(),
                    explanation: format!("{}：{}", r.spelling, r.definition),
                })
                .collect();
            let content = BankQuestionContent {
                target: main.clone(),
                prompt: main.definition.clone(),
                answer_profile: ctx.english_variant.clone(),
                question_level: ctx.cefr_level.clone(),
                explanation: options
                    .iter()
                    .map(|o| o.explanation.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                options,
                correct_option_id: "A".into(),
                concerns: vec![],
            };
            if content.explanation.chars().count() > 2000 || content.prompt.chars().count() > 2000 {
                return Ok(Err("target_ineligible"));
            }
            if !seed.is_nil() {
                source::validate_question(tx, &content).await?;
            }
            answer.choice = Some(ChoiceSnapshot {
                usage: None,
                usage_translation: None,
                deferred: false,
                question_id: main.source.definition_id,
                revision: 1,
                options: content
                    .options
                    .iter()
                    .map(|o| LearningOption {
                        spelling: o.candidate.spelling.clone(),
                        option_id: o.option_id.clone(),
                    })
                    .collect(),
                correct_option_id: "A".into(),
                strategy_version: Some(VERSION.into()),
                supplemental_entries: wrong
                    .iter()
                    .map(|r| r.source.entry_id)
                    .filter(|id| !self.members.contains(&(t.key.0, *id)))
                    .collect(),
                content,
            });
        }
        Ok(Ok(main))
    }
    pub(crate) async fn preview(
        &mut self,
        tx: &mut Tx<'_>,
        candidate: &mut Candidate,
        ctx: &LearningContext,
        direction: Direction,
    ) -> Result<Result<(), &'static str>, AppError> {
        let (Some(id), Some(publication), Some(sense)) = (
            candidate.entry_id,
            candidate.publication_id,
            candidate.sense_id,
        ) else {
            return Ok(Err("target_ineligible"));
        };
        let t = Target {
            key: (candidate.source_wordlist_id, id),
            publication,
            sense,
            membership: candidate.source_membership_id,
            direction,
        };
        let mut next = candidate.answer.clone();
        let r = match self.assemble(tx, &t, ctx, Uuid::nil(), &mut next).await? {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        if !candidate.form_ids.contains(&r.source.form_id)
            || candidate
                .answer
                .keys
                .iter()
                .any(|k| crate::learning_tasks::question::leaks(&r.definition, k))
        {
            return Ok(Err("target_ineligible"));
        }
        candidate.definition_id = Some(r.source.definition_id);
        candidate.prompt.definition = r.definition;
        // The plan carries the selected meanings only. A preview proves a
        // compatible draw exists without committing the cycle to its distractors.
        if let Some(multi) = &mut next.multi_select {
            multi.options.retain(|o| o.correct);
        }
        if let Some(choice) = &mut next.choice {
            choice.deferred = true;
            choice.supplemental_entries.clear();
            choice.options.clear();
            choice.correct_option_id.clear();
            choice.content.options.clear();
            choice.content.explanation.clear();
            choice.content.correct_option_id.clear();
        }
        candidate.answer = next;
        Ok(Ok(()))
    }
    // A class assignment snapshots its final questions at publication, without
    // opening a personal run. The private membership ID keeps both previews of
    // the same inputs stable; the public option IDs are still randomized later.
    pub(crate) async fn freeze_assignment(
        &mut self,
        tx: &mut Tx<'_>,
        candidate: &mut Candidate,
        ctx: &LearningContext,
    ) -> Result<bool, AppError> {
        let (Some(id), Some(publication), Some(sense)) = (
            candidate.entry_id,
            candidate.publication_id,
            candidate.sense_id,
        ) else {
            return Ok(false);
        };
        let target = Target {
            key: (candidate.source_wordlist_id, id),
            publication,
            sense,
            membership: candidate.source_membership_id,
            direction: if candidate.answer.multi_select.is_some() {
                Direction::Multi
            } else {
                Direction::Meaning
            },
        };
        let sources = correct_sources(&candidate.answer);
        let Ok(_) = self
            .assemble(tx, &target, ctx, target.membership, &mut candidate.answer)
            .await?
        else {
            return Ok(false);
        };
        Ok(sources == correct_sources(&candidate.answer))
    }

    async fn refresh(
        &mut self,
        tx: &mut Tx<'_>,
        q: &QuestionRow,
        ctx: &LearningContext,
        answer: &mut AnswerSnapshot,
        seed: Uuid,
        reverse: bool,
    ) -> Result<bool, AppError> {
        let (Some(id), Some(publication), Some(sense)) = (q.entry_id, q.publication_id, q.sense_id)
        else {
            return Ok(false);
        };
        let direction = if answer.multi_select.is_some() {
            Direction::Multi
        } else if reverse {
            Direction::Spelling
        } else {
            Direction::Meaning
        };
        let t = Target {
            key: (q.source_wordlist_id, id),
            publication,
            sense,
            membership: q.source_membership_id,
            direction,
        };
        let original = correct_sources(answer);
        let Ok(_) = self.assemble(tx, &t, ctx, seed, answer).await? else {
            return Ok(false);
        };
        if original != correct_sources(answer) {
            return Ok(false);
        }
        if let Some(m) = &mut answer.multi_select {
            m.shuffle();
        }
        super::learning::shuffle_answer(answer, None);
        Ok(true)
    }
}
fn correct_sources(a: &AnswerSnapshot) -> HashSet<super::dto::QuestionSource> {
    a.multi_select
        .iter()
        .flat_map(|m| {
            m.options
                .iter()
                .filter(|o| o.correct)
                .map(|o| o.source.clone())
        })
        .chain(a.choice.iter().map(|c| c.content.target.source.clone()))
        .collect()
}
pub(crate) fn is_list(a: &AnswerSnapshot) -> bool {
    a.multi_select.as_ref().is_some_and(|m| m.list_scoped)
        || a.choice
            .as_ref()
            .is_some_and(|c| c.strategy_version.as_deref() == Some(VERSION))
}

pub(crate) async fn refresh_run(
    tx: &mut Tx<'_>,
    run: Uuid,
    settings: &serde_json::Value,
    reverse: bool,
    ranking_enabled: bool,
) -> Result<(), AppError> {
    #[derive(sqlx::FromRow)]
    struct PlannedQuestion {
        #[sqlx(flatten)]
        question: QuestionRow,
        run_seed: Uuid,
    }
    let rows: Vec<PlannedQuestion> = sqlx::query_as(
        "SELECT q.*, r.seed AS run_seed FROM learning_questions q
         JOIN learning_runs r ON r.id=q.run_id
         WHERE q.run_id=$1 AND NOT EXISTS (SELECT FROM learning_answers a WHERE a.question_id=q.id)
           AND ((r.practice_mode IS DISTINCT FROM 'skill_v1' AND q.answer_snapshot#>>'{multi_select,list_scoped}'='true')
             OR q.answer_snapshot#>>'{choice,strategy_version}'=$2)
         ORDER BY q.position",
    )
    .bind(run)
    .bind(VERSION)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if rows.is_empty() {
        return Ok(());
    }
    let ctx: LearningContext =
        serde_json::from_value(settings.clone()).map_err(AppError::internal)?;
    let mut pool = Pool::load(
        tx,
        rows.iter().map(|r| r.question.source_wordlist_id).collect(),
        &ctx,
    )
    .await?;
    pool.use_rank_cache = ranking_enabled;
    // Public question IDs must not reveal the preferred answer lengths.
    // Each position draws independently from this run's private random seed.
    // Reloads and idempotent requests read the frozen snapshot.
    for PlannedQuestion {
        question: q,
        run_seed,
    } in &rows
    {
        let digest = Sha256::new()
            .chain_update(run_seed.as_bytes())
            .chain_update(q.position.to_be_bytes())
            .finalize();
        let seed = Uuid::from_slice(&digest[..16]).expect("16 bytes from SHA-256");
        let mut answer =
            serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
        if !pool
            .refresh(tx, q, &ctx, &mut answer, seed, reverse)
            .await?
        {
            return Err(super::conflict("练习释义或候选来源已变化，请重新预览"));
        }
        sqlx::query("UPDATE learning_questions SET answer_snapshot=$2 WHERE id=$1")
            .bind(q.id)
            .bind(Json(answer))
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    Ok(())
}
pub(crate) async fn refresh_retry(
    tx: &mut Tx<'_>,
    q: &QuestionRow,
    run: &crate::learning_tasks::repository::RunRow,
    answer: &mut AnswerSnapshot,
    ranking_enabled: bool,
) -> Result<bool, AppError> {
    if !is_list(answer) {
        return Ok(true);
    }
    let ctx: LearningContext =
        serde_json::from_value(run.settings_snapshot.clone()).map_err(AppError::internal)?;
    let mut pool = Pool::load(tx, vec![q.source_wordlist_id], &ctx).await?;
    pool.use_rank_cache = ranking_enabled;
    pool.refresh(
        tx,
        q,
        &ctx,
        answer,
        Uuid::now_v7(),
        run.question_type == super::learning::CHOICE,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn rows(labels: &[&str]) -> Vec<Row> {
        labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let id = Uuid::from_u128(i as u128 + 1);
                Row {
                    candidate_ref: i.to_string(),
                    source: crate::question_bank::dto::QuestionSource {
                        entry_id: id,
                        publication_id: id,
                        pos_id: id,
                        sense_id: id,
                        definition_id: id,
                        form_id: id,
                    },
                    content_fingerprint: i.to_string(),
                    spelling: format!("item{i}"),
                    part_of_speech: "noun".into(),
                    level: "A1".into(),
                    definition: label.to_string(),
                    other_definitions: vec![],
                    accepted_spellings: vec![format!("item{i}")],
                    answer_profile: "AmE".into(),
                    form_type: "base".into(),
                    teaching_eligible: true,
                }
            })
            .collect()
    }
    fn ranked<'a>(
        options: &'a [Row],
        evidence: &'a Evidence,
        synonyms: &'a Synonyms,
        local: usize,
    ) -> Vec<Ranked<'a>> {
        options
            .iter()
            .enumerate()
            .map(|(i, row)| Ranked {
                row,
                context: Context::default(),
                evidence,
                synonyms,
                terms: &[],
                local: i < local,
                score: 1,
                display_length: display_length(row, false),
                related: false,
                label: Fields::for_label(row),
                spelling: Fields::default(),
                contrast: 0,
                topics: Topics::for_row(row),
                spare: 0,
            })
            .collect()
    }

    #[test]
    fn current_untranslated_arrival_only_blocks_an_attested_matching_reading() {
        use super::super::semantics::verb_evidence_for_test;
        use serde_json::json;

        let unused = Evidence::default();
        let synonyms = Synonyms::default();
        let mut options = rows(&["使；让", "到达"]);
        for (row, spelling) in options.iter_mut().zip(["make", "reach"]) {
            row.spelling = spelling.into();
            row.accepted_spellings = vec![spelling.into()];
            row.part_of_speech = "verb".into();
        }
        let check = |target_gloss: &str, tags: &[&str], other_gloss: &str, compatible| {
            let target = verb_evidence_for_test(json!([
                {"translations":["使；让"],"glosses":["to cause an event"]},
                {"glosses":[target_gloss],"tags":tags}
            ]));
            let other = verb_evidence_for_test(json!([
                {"translations":["到达"],"glosses":[other_gloss]}
            ]));
            let mut choices = ranked(&options, &unused, &synonyms, 2);
            choices[0].evidence = &target;
            choices[1].evidence = &other;
            for choice in &mut choices {
                choice.context = choice.evidence.choice_context(choice.row, &[]).unwrap();
            }
            assert_eq!(
                choices[0].compatible(&choices[1]),
                compatible,
                "{target_gloss} / {other_gloss}"
            );
            assert_eq!(choices[1].compatible(&choices[0]), compatible);
        };
        let destination = "To arrive at a destination, usually at or by a certain time.";
        let place = "To arrive at (a place) by effort of any kind.";
        check(destination, &["colloquial"], place, false);
        check("To arrive at a location by foot.", &[], place, false);
        check(destination, &["obsolete"], place, true);
        check(destination, &["figuratively"], place, true);
        check(
            "To return to a place after a trip.",
            &[],
            "To return to the location.",
            false,
        );
        check("To depart from a place.", &[], place, true);
        check("To arrive at a conclusion after debate.", &[], place, true);
        check("To try to arrive at a destination.", &[], place, true);
        check("To depart for a destination.", &[], place, true);
        check(destination, &[], "To stretch out the hand.", true);
    }

    #[test]
    fn reviewed_readings_preserve_negated_alternatives_in_both_directions() {
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        for (spelling, positive, contrast, negative, actual) in [
            ("go", "去；前往", "stay", "留下；不离开", "出走；离开"),
            (
                "see",
                "看见；看到",
                "ignore",
                "忽略；没有观看",
                "观看；留意",
            ),
            ("show", "展示", "cancel", "取消；未播出", "放映；播出"),
        ] {
            let mut options = rows(&[positive, negative, actual]);
            for (row, word) in options.iter_mut().zip([spelling, contrast, "alternate"]) {
                row.spelling = word.into();
                row.accepted_spellings = vec![word.into()];
            }
            let r = ranked(&options, &evidence, &synonyms, 3);
            assert!(
                r[0].compatible(&r[1]) && r[1].compatible(&r[0]),
                "{spelling} / {negative}"
            );
            assert!(!r[0].compatible(&r[2]) && !r[2].compatible(&r[0]));
        }
    }

    #[test]
    fn scarce_contrast_does_not_force_one_candidate_into_every_draw() {
        for available in 0..=4 {
            let preferred = (0..=u8::MAX)
                .filter(|&bit| prefer_contrast(available, bit))
                .count();
            assert_eq!(preferred, [0, 64, 128, 192, 192][available as usize]);
        }
    }

    #[test]
    fn use_available_semantic_peers_before_filling_with_unrelated_words() {
        // Unseen classroom vocabulary. Only three fruit distractors are
        // available, but the other five items give the set room to vary.
        let mut items = rows(&[
            "梨子", "葡萄", "芒果", "西瓜", "书桌", "车站", "帽子", "歌曲", "剧场",
        ]);
        for (row, name) in items.iter_mut().zip([
            "pear",
            "grape",
            "mango",
            "watermelon",
            "desk",
            "station",
            "hat",
            "song",
            "theater",
        ]) {
            row.spelling = name.into();
            row.accepted_spellings = vec![name.into()];
        }
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let mut candidates = ranked(&items, &evidence, &synonyms, 0);
        let (positive, wrong) = candidates.split_at_mut(1);
        for candidate in wrong.iter_mut() {
            candidate.rank_score(positive, false);
        }
        let mut observed = HashSet::new();
        let mut successes = 0;
        for trial in 0..128 {
            let seed = Uuid::from_u128(trial * 257);
            let (set, hint) = Combinations::new(wrong, 3)
                .sample(
                    0,
                    2000,
                    LengthProfile { low: 2, high: 2 },
                    LengthGoal::Any,
                    seed,
                    &HashMap::new(),
                )
                .unwrap();
            assert!(!hint);
            successes += usize::from(set.iter().filter(|&&idx| idx < 3).count() >= 2);
            observed.insert(set);
        }
        assert!(successes >= 116, "only {successes} draws had enough peers");
        assert!(observed.len() >= 6, "the distractor set became fixed");
    }

    #[test]
    fn comparable_peers_rotate_without_a_permanent_high_score_pair() {
        let candidates = rows(&[
            "吉他", "钢琴", "小号", "长笛", "大鼓", "风琴", "白纸", "书包", "江河", "客厅", "彩灯",
            "水塘",
        ]);
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let mut options = ranked(&candidates, &evidence, &synonyms, 0);
        for (peer, strength) in options.iter_mut().zip([12, 11, 10, 9, 8, 7]) {
            peer.contrast = strength;
            peer.related = true;
        }
        let mut exposure = [0; 6];
        let mut distinct = HashSet::new();
        for step in 1..=128 {
            let (set, hint) = Combinations::new(&options, 3)
                .sample(
                    0,
                    2000,
                    LengthProfile { low: 2, high: 2 },
                    LengthGoal::Any,
                    Uuid::from_u128(step * 257),
                    &HashMap::new(),
                )
                .unwrap();
            assert!(!hint);
            assert!(set.iter().filter(|&&index| index < 6).count() >= 2);
            for &index in &set {
                if let Some(count) = exposure.get_mut(index) {
                    *count += 1;
                }
            }
            distinct.insert(set);
        }
        assert!(
            exposure.iter().all(|&count| count > 0 && count < 110),
            "{exposure:?}"
        );
        assert!(
            distinct.len() >= 32,
            "only {} distinct triples",
            distinct.len()
        );
    }

    #[test]
    fn a_single_available_contrast_survives_length_preferences_without_forcing_the_fillers() {
        let mut items = rows(&[
            "星期一",
            "星期六",
            "图书馆",
            "艺术家",
            "博物馆",
            "工程师",
            "计算机",
            "收音机",
            "图书室",
        ]);
        for (row, word) in items.iter_mut().zip([
            "monday", "saturday", "library", "artist", "museum", "engineer", "computer", "radio",
            "study",
        ]) {
            row.spelling = word.into();
            row.accepted_spellings = vec![word.into()];
        }
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let mut candidates = ranked(&items, &evidence, &synonyms, 0);
        let (positive, wrong) = candidates.split_at_mut(1);
        for candidate in wrong.iter_mut() {
            candidate.rank_score(positive, false);
        }
        let mut observed = HashSet::new();
        let mut misses = 0;
        for n in 1..=64 {
            let seed = Uuid::from_u128(n * 257);
            let (set, hint) = Combinations::new(wrong, 3)
                .sample(
                    0,
                    2000,
                    LengthProfile { low: 3, high: 3 },
                    LengthGoal::Uniform,
                    seed,
                    &HashMap::new(),
                )
                .unwrap();
            assert!(!hint);
            if set.contains(&0) {
                observed.insert(set);
            } else {
                misses += 1;
            }
        }
        assert!(misses <= 3, "{misses} misses in 64 trials");
        assert!(observed.len() >= 10);
    }

    #[test]
    fn visible_spelling_contrasts_include_one_missing_or_swapped_letter() {
        assert!(similar_spelling("plane", "planet"));
        assert!(similar_spelling("planet", "plane"));
        assert!(similar_spelling("trial", "trail"));
        assert!(!similar_spelling("plane", "plateau"));
        assert!(!similar_spelling("plane", "plane"));
        assert!(!similar_spelling("at", "cat"));
        let mut options = rows(&["飞机", "行星"]);
        options[0].spelling = "plane".into();
        options[1].spelling = "planet".into();
        let evidence = Evidence::default();
        let synonyms = Synonyms::default();
        let mut choices = ranked(&options, &evidence, &synonyms, 0);
        let mut wrong = choices.pop().unwrap();
        wrong.rank_score(&choices, false);
        assert!(!wrong.related);
        wrong.rank_score(&choices, true);
        assert!(wrong.related);
    }

    #[test]
    fn trimming_reserves_visible_contrasts_past_equal_length_fillers() {
        let options = rows(&[
            "春夏", "东南", "衣食", "风花", "梅兰", "笔墨", "江河", "琴棋", "花草", "酸甜", "金银",
            "平原", "苹果", "香蕉", "橙子",
        ]);
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        for local in [0, 2, 15] {
            let mut choices = ranked(&options, &evidence, &synonyms, local);
            for r in &mut choices[12..] {
                r.related = true;
            }
            let (short, maximum) =
                feasible(choices, 3, 2000, Some(LengthProfile { low: 2, high: 2 })).unwrap();
            assert_eq!(maximum, local.min(3));
            assert!(short.iter().filter(|r| r.local).count() <= 12);
            assert!(short.iter().filter(|r| !r.local).count() <= 12);
            assert_eq!(short.iter().filter(|r| r.related).count(), 3);
        }
    }

    #[test]
    fn shortlist_keeps_a_complete_safe_set_with_the_same_local_count() {
        let mut options = rows(&[
            "春夏秋冬",
            "东南西北",
            "衣食住行",
            "风花雪月",
            "梅兰竹菊",
            "笔墨纸砚",
            "江河湖海",
            "琴棋书画",
            "花草树木",
            "酸甜苦辣",
            "金银铜铁",
            "油盐酱醋",
            "无法搭配的候选甲",
            "无法搭配的候选乙",
            "可以搭配的其他词义",
        ]);
        let conflicts: Vec<_> = options[..12].iter().map(|r| r.definition.clone()).collect();
        for r in &mut options[12..14] {
            r.other_definitions = conflicts.clone();
        }
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let correct = LengthProfile { low: 8, high: 8 };
        for (local, space, expected_local, expected_hint) in [
            (15, 2000, 3, false),
            (14, 2000, 3, true),
            (15, 36, 3, true),
            (0, 2000, 0, false),
        ] {
            let choices = ranked(&options, &evidence, &synonyms, local);
            let (short, maximum) = feasible(choices, 3, space, Some(correct)).unwrap();
            assert_eq!(maximum, expected_local);
            let (chosen, hint) = Combinations::new(&short, 3)
                .sample(
                    maximum,
                    space,
                    correct,
                    LengthGoal::Any,
                    Uuid::nil(),
                    &HashMap::new(),
                )
                .unwrap();
            assert_eq!(hint, expected_hint, "local={local} budget={space}");
            assert_eq!(
                chosen.iter().any(|&i| short[i].display_length == 9),
                !expected_hint
            );
            assert!(
                chosen
                    .iter()
                    .map(|&i| option_cost(short[i].row))
                    .sum::<usize>()
                    <= space
            );
        }
    }

    #[test]
    fn multi_draw_does_not_lock_correct_answers_to_the_middle_or_either_end() {
        let options = rows(&["甲乙", "丙丁戊", "一二三四五六七", "八九十百千万亿兆"]);
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let correct = LengthProfile { low: 4, high: 6 };
        let mut ranks = [0; 3];
        for attempt in 1..=96 {
            let seed = Uuid::from_u128(attempt);
            let choices = ranked(&options, &evidence, &synonyms, 4);
            let (short, local) = feasible(choices, 2, 0, Some(correct)).unwrap();
            let (chosen, hint) = Combinations::new(&short, 2)
                .sample(
                    local,
                    0,
                    correct,
                    LengthGoal::for_draw(seed, false, true),
                    seed,
                    &HashMap::new(),
                )
                .unwrap();
            assert!(!hint);
            let below = chosen
                .iter()
                .filter(|&&i| short[i].display_length < 4)
                .count();
            ranks[below] += 1;
            if attempt == 4 {
                assert!(ranks[1] < 4, "middle guessed all four draws");
            }
        }
        assert!(ranks.iter().all(|&n| n > 0 && n <= 48), "{ranks:?}");
    }

    fn run(labels: &[&str], local: usize, limit: usize) -> (Vec<String>, usize) {
        let options = rows(labels);
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let safe = ranked(&options, &evidence, &synonyms, local);
        let (short, count) = feasible(safe, 3, limit, None).unwrap();
        (
            short
                .into_iter()
                .map(|r| r.row.definition.clone())
                .collect(),
            count,
        )
    }
    #[test]
    fn unselected_modern_readings_cannot_be_displayed_as_wrong_options() {
        let missing_translations = [
            ("tell", "告诉；告知", "order", "命令；下令"),
            ("tell", "告诉；告知", "see", "明白；看出"),
            ("go", "去；前往", "leave", "离开；出发"),
            ("class", "班级；一班学生", "course", "课程"),
            ("show", "给……看；展示", "air", "播出；播放"),
            ("see", "看见；看到", "picture", "想象；在脑海中描绘"),
            ("see", "明白；看出", "watch", "观看；注视"),
            ("run", "经营；管理", "air", "播出；播放"),
            ("run", "跑；奔跑", "hold", "举行；举办"),
            ("hold", "举行；举办", "feel", "认为；觉得"),
            ("look", "看起来；显得", "watch", "观看；注视"),
            ("note", "纸币", "letter", "信；信函"),
            ("order", "顺序；次序", "class", "社会阶层"),
            ("stand", "站立；起身", "place", "放置；安放"),
            ("plant", "种植", "put", "放；安置"),
            ("leave", "离开", "make", "使；让"),
            ("leave", "离开", "bring", "带来；导致"),
            ("carry", "携带", "air", "播出；播放"),
            ("go", "去", "match", "匹配；相符"),
            ("face", "面对", "cover", "覆盖；遮住"),
            ("act", "行动", "look", "看起来；显得"),
            ("cover", "包含", "air", "播出；播放"),
            ("turn", "转向", "earn", "赚得"),
            ("run", "跑", "drive", "驱动"),
            ("play", "玩", "behave", "表现；举止"),
            ("give", "给", "hold", "举行；举办"),
            ("carry", "搬运", "act", "表现；举止"),
            ("keep", "保存", "manage", "经营；管理"),
            ("form", "形式", "class", "班级；一班学生"),
            ("reach", "到达", "hand", "递给；交给"),
            ("book", "书；书籍", "leave", "离开；出发"),
        ];
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        for (word, meaning, other, definition) in missing_translations {
            let mut options = rows(&[meaning, definition]);
            for (row, spelling) in options.iter_mut().zip([word, other]) {
                row.spelling = spelling.into();
                row.accepted_spellings = vec![spelling.into()];
            }
            let ranked = ranked(&options, &evidence, &synonyms, 0);
            assert!(!ranked[0].compatible(&ranked[1]), "{word} / {definition}");
        }
    }

    #[test]
    fn equally_close_length_pivots_can_rotate_beyond_the_initial_witness() {
        let candidates = rows(&[
            "苹果", "橘子", "樱桃", "菠萝", "葡萄", "柚子", "梨子", "香蕉", "蜜桃", "荔枝", "芒果",
            "西瓜", "柿子", "柠檬", "橙子", "李子",
        ]);
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let mut always: HashSet<_> = (0..candidates.len()).collect();
        for start in 0..candidates.len() {
            let mut options = ranked(&candidates, &evidence, &synonyms, 0);
            for (i, row) in options.iter_mut().enumerate() {
                row.spare = 1 + ((start + i) % candidates.len()) as u32;
            }
            let (short, _) =
                feasible(options, 3, 2000, Some(LengthProfile { low: 2, high: 2 })).unwrap();
            assert_eq!(short.len(), 12);
            always.retain(|&i| {
                short
                    .iter()
                    .any(|row| row.row.source == candidates[i].source)
            });
        }
        // The proof set is retained. Equal-length pivots should not also
        // lock a particular row into every shortlist.
        assert!(always.len() <= 3, "{always:?}");
    }

    #[test]
    fn strong_hint_detection_uses_the_closest_edges_of_both_answer_sets() {
        let single = |n| LengthProfile { low: n, high: n };
        let wrong = LengthProfile { low: 3, high: 6 };
        assert!(single(9).strong_hint(wrong));
        assert!(!single(8).strong_hint(wrong));
        assert!(single(1).strong_hint(wrong));
        assert!(!single(2).strong_hint(wrong));
        let two_correct = LengthProfile { low: 8, high: 15 };
        assert!(!two_correct.strong_hint(wrong));
        assert!(!two_correct.strong_hint(LengthProfile { low: 2, high: 12 }));
    }

    #[test]
    fn scarce_length_match_cannot_force_a_unique_set_of_distractors() {
        let candidates = rows(&[
            "橙子",
            "香蕉",
            "苹果",
            "柠檬汁",
            "葡萄汁",
            "西瓜汁",
            "蓝莓汁",
        ]);
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let choices = ranked(&candidates, &evidence, &synonyms, 0);
        let correct = LengthProfile { low: 2, high: 2 };
        let mut sets = HashSet::new();
        for n in 1..=32 {
            let (set, hint) = Combinations::new(&choices, 3)
                .sample(
                    0,
                    2000,
                    correct,
                    LengthGoal::Uniform,
                    Uuid::from_u128(n),
                    &HashMap::new(),
                )
                .unwrap();
            assert!(!hint);
            sets.insert(set);
        }
        assert!(
            sets.len() > 1,
            "one scarce length shape captured every draw"
        );
    }

    #[test]
    fn combination_draw_can_choose_different_safe_sets_without_losing_local_options() {
        let options = rows(&["橙子", "香蕉", "苹果", "葡萄", "西瓜", "柚子"]);
        let mut evidence = Evidence::default();
        evidence.complete = true;
        let synonyms = Synonyms::default();
        let mut choices = ranked(&options, &evidence, &synonyms, 5);
        choices[0].related = true;
        choices[1].related = true;
        let correct = LengthProfile { low: 2, high: 2 };
        let sample = |seed| {
            let (chosen, hint) = Combinations::new(&choices, 2)
                .sample(2, 0, correct, LengthGoal::Any, seed, &HashMap::new())
                .unwrap();
            assert!(!hint);
            assert!(chosen.iter().all(|&i| i < 5));
            chosen
        };
        let mut neutral_sets = HashSet::new();
        let mut contrast_sets = HashSet::new();
        for low in 1..=40 {
            let requested = Uuid::from_u128(low);
            let preferred = sample(requested);
            assert_eq!(preferred, sample(requested));
            assert!(preferred.iter().any(|&i| i < 2));
            contrast_sets.insert(preferred);
            neutral_sets.insert(sample(Uuid::from_u128(256 + low)));
        }
        assert!(contrast_sets.len() > 3);
        assert!(neutral_sets.iter().any(|set| set.iter().all(|&i| i >= 2)));
    }

    #[test]
    fn repeated_conflicts_must_not_hide_the_local_solution() {
        let mut labels = vec!["衣物"; 32];
        labels.extend(["小零食"; 32]);
        labels.extend(["衣物甲乙", "衣物丙丁", "额外选项"]);
        let (short, count) = run(&labels, 66, 2000);
        assert_eq!(count, 3);
        assert!(short.contains(&"衣物甲乙".to_owned()) && short.contains(&"衣物丙丁".to_owned()));
        assert!(!short.contains(&"额外选项".to_owned()));
    }
    #[test]
    fn ranker_cannot_receive_an_unreachable_or_oversized_supplement() {
        let (short, count) = run(
            &[
                "苹果",
                "香蕉",
                "苹果树",
                "非常长的定义将使解析长度超过上限",
                "橙子",
            ],
            2,
            27,
        );
        assert_eq!(count, 2);
        assert_eq!(short, ["苹果", "香蕉", "橙子"]);
    }
}
