//! Wordlist authors select the positive meanings. Never persist a distractor
//! assignment on a word. The deterministic preview and the per-attempt draw
//! share exactly the same eligibility checks.
use super::{
    dto::{BankQuestionContent, BankQuestionOption, QuestionCandidate as Row},
    learning::ChoiceSnapshot,
    semantics::{Context, Evidence, meanings_overlap, reviewed_term_overlaps},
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
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(super) const VERSION: &str = "list_meanings_v1";
type Key = (Uuid, Uuid);
type Membership = (Uuid, Uuid, Option<Json<WordlistMeaningSelection>>);
type Synonyms = (HashSet<Uuid>, HashSet<String>);
#[derive(Default)]
pub(crate) struct Pool {
    pub(crate) prepare: bool,
    pub(crate) queue: crate::learning_tasks::question::structured::WordlistQueue,
    overlapping: HashSet<Key>,
    selections: HashMap<Key, WordlistMeaningSelection>,
    members: HashSet<Key>,
    rows: Vec<Row>,
    evidence: HashMap<Vec<String>, Evidence>,
    synonyms: HashMap<Uuid, Synonyms>,
    equivalents: HashMap<(Uuid, Uuid), Vec<String>>,
    extras: HashSet<String>,
    extras_ids: HashSet<Uuid>,
    ai_start: Option<usize>,
    ambiguous: HashSet<Uuid>,
}
struct Ranked<'a> {
    row: &'a Row,
    context: Context,
    evidence: &'a Evidence,
    synonyms: &'a Synonyms,
    terms: &'a [String],
    local: bool,
    suggested: bool,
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
            || other.evidence.conflicts_with_translations(self.terms)
            || self.terms.iter().any(|term| {
                b.other_definitions
                    .iter()
                    .chain([&b.definition])
                    .chain(other.terms)
                    .any(|d| reviewed_term_overlaps(term, d))
            })
            || self.evidence.conflicts(other.evidence, a, b)
    }
    fn compatible(&self, other: &Self) -> bool {
        !self.excludes(other) && !other.excludes(self)
    }
    fn score(&self, t: &Self, reverse: bool) -> u32 {
        let related = t
            .context
            .quality(t.row, &self.context, self.row)
            .unwrap_or_default();
        let length = |r: &Row| {
            if reverse {
                r.spelling.chars().count()
            } else {
                r.definition.chars().count()
            }
        };
        let near = length(t.row).abs_diff(length(self.row)).min(5) as u32;
        25 + u32::from(related.min(40))
            + if t.row.level == self.row.level { 20 } else { 0 }
            + (15 - 3 * near)
    }
}

// Exponential race gives weighted sampling without replacement. Each new
// instance has its own seed. A preview uses a constant seed and stable keys.
fn draw(seed: Uuid, row: &Row, weight: u32) -> f64 {
    let mut h = Sha256::new();
    h.update(seed.as_bytes());
    h.update(row.candidate_ref.as_bytes());
    let n = u64::from_be_bytes(h.finalize()[..8].try_into().unwrap()) >> 11;
    -(((n + 1) as f64) / ((1u64 << 53) as f64 + 2.)).ln() / f64::from(weight)
}
fn combination<'a>(
    rows: &[Ranked<'a>],
    count: usize,
    min_local: usize,
    chosen: &mut Vec<usize>,
    from: usize,
) -> bool {
    if chosen.len() == count {
        return min_local == 0;
    }
    for i in from..rows.len() {
        if rows.len() - i < count - chosen.len() || (!rows[i].local && min_local > 0) {
            break;
        }
        if chosen.iter().all(|&j| rows[j].compatible(&rows[i])) {
            chosen.push(i);
            if combination(
                rows,
                count,
                min_local.saturating_sub(usize::from(rows[i].local)),
                chosen,
                i + 1,
            ) {
                return true;
            }
            chosen.pop();
        }
    }
    false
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
        for chunk in ids.chunks(64) {
            let rows = source::candidates(tx, chunk, &ctx.cefr_level, &ctx.english_variant).await?;
            let pubs: Vec<_> = rows.iter().map(|r| r.source.publication_id).collect();
            self.equivalents
                .extend(source::sense_equivalents(tx, &pubs).await?);
            for r in rows.into_iter().filter(|r| r.teaching_eligible) {
                if !self.evidence.contains_key(&r.accepted_spellings) {
                    self.evidence.insert(
                        r.accepted_spellings.clone(),
                        Evidence::load_for_structure(tx, &r.accepted_spellings).await?,
                    );
                }
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    self.synonyms.entry(r.source.entry_id)
                {
                    slot.insert(source::synonym_refs(tx, r.source.entry_id).await?);
                }
                self.rows.push(r);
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
            suggested: false,
        })
    }
    fn select(
        &self,
        key: Key,
        positive: &[Row],
        n: usize,
        reverse: bool,
        seed: Uuid,
        extras: bool,
    ) -> Result<Vec<Row>, &'static str> {
        let good: Vec<_> = positive
            .iter()
            .filter_map(|r| self.rank(r, key.0))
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
        for (index, row) in self.rows.iter().enumerate() {
            let suggested = self.ai_start.is_some_and(|start| index >= start);
            let id = row.source.entry_id;
            let local = self.members.contains(&(key.0, id));
            if id == key.1
                || (!local && (!extras || (!suggested && !self.extras_ids.contains(&id))))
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
            r.suggested = suggested;
            let score = good.iter().map(|p| r.score(p, reverse)).max().unwrap();
            options.push((draw(seed, row, score), r));
        }
        options.sort_by(|a, b| {
            b.1.local
                .cmp(&a.1.local)
                .then(a.1.suggested.cmp(&b.1.suggested))
                .then(a.0.total_cmp(&b.0))
        });
        let mut seen = HashSet::new();
        let choices: Vec<_> = options
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| {
                !seen.contains(&r.row.source.entry_id)
                    && good.iter().all(|p| p.compatible(r))
                    && seen.insert(r.row.source.entry_id)
            })
            .take(12)
            .collect();
        let mut chosen = Vec::new();
        for local in (0..=n).rev() {
            if combination(&choices, n, local, &mut chosen, 0) {
                return Ok(chosen.into_iter().map(|i| choices[i].row.clone()).collect());
            }
        }
        // A random shortlist may miss the only compatible combination.
        // Recompute the preview draw with current evidence before escalating tiers.
        if !seed.is_nil() {
            return self.select(key, positive, n, reverse, Uuid::nil(), extras);
        }
        Err("insufficient_distractors")
    }
    async fn supplement(
        &mut self,
        tx: &mut Tx<'_>,
        ctx: &LearningContext,
        pos: &str,
    ) -> Result<(), AppError> {
        if !self.extras.insert(pos.to_owned()) {
            return Ok(());
        }
        let known: Vec<_> = self.rows.iter().map(|r| r.source.entry_id).collect();
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT DISTINCT c.entry_id FROM learning_source.next_choice_candidates c
        JOIN learning_source.current_publications p ON p.publication_id=c.publication_id AND p.entry_id=c.entry_id
        WHERE c.answer_profile=$1 AND c.level<=$2 AND c.part_of_speech=$3 AND p.is_next AND p.teaching_eligible
        AND NOT (c.entry_id=ANY($4)) ORDER BY c.entry_id LIMIT 64")
        .bind(&ctx.english_variant).bind(&ctx.cefr_level).bind(pos).bind(known)
        .fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        self.extras_ids.extend(ids.iter().copied());
        self.extend(tx, &ids, ctx).await
    }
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
        let n = if many { 2 } else { 3 };
        let mut wrong = self.select(t.key, &positive, n, reverse, seed, false);
        if matches!(wrong, Err("insufficient_distractors")) {
            for p in &positive {
                self.supplement(tx, ctx, &p.part_of_speech).await?;
            }
            wrong = self.select(t.key, &positive, n, reverse, seed, true);
        }
        if matches!(wrong, Err("insufficient_distractors")) {
            let (approved, queued) =
                crate::learning_tasks::question::structured::wordlist_suggestions(
                    tx,
                    &positive,
                    &ctx.cefr_level,
                    self.prepare,
                    &mut self.queue,
                )
                .await?;
            if queued {
                return Ok(Err("preparing_distractors"));
            }
            if !approved.is_empty() {
                let start = self.rows.len();
                let ids: HashSet<_> = approved.keys().map(|r| r.entry_id).collect();
                self.extend(tx, &ids.into_iter().collect::<Vec<_>>(), ctx)
                    .await?;
                // A review returns search hints only. Re-read each native publication,
                // match its exact fingerprint and re-run the usual contrast checks.
                let mut added = self.rows.split_off(start);
                added.retain(|r| {
                    approved.get(&r.source) == Some(&r.content_fingerprint)
                        && !self.rows.iter().any(|old| old.source == r.source)
                });
                self.ai_start = Some(start);
                self.rows.extend(added);
                wrong = self.select(t.key, &positive, n, reverse, seed, true);
                self.rows.truncate(start);
                self.ai_start = None;
            }
        }
        let wrong = match wrong {
            Ok(rows) => rows,
            Err(e) => return Ok(Err(e)),
        };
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
fn is_list(a: &AnswerSnapshot) -> bool {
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
) -> Result<(), AppError> {
    let rows:Vec<QuestionRow>=sqlx::query_as("SELECT * FROM learning_questions WHERE run_id=$1 AND (answer_snapshot#>>'{multi_select,list_scoped}'='true' OR answer_snapshot#>>'{choice,strategy_version}'=$2) ORDER BY position")
        .bind(run).bind(VERSION).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    if rows.is_empty() {
        return Ok(());
    }
    let ctx: LearningContext =
        serde_json::from_value(settings.clone()).map_err(AppError::internal)?;
    let mut pool = Pool::load(
        tx,
        rows.iter().map(|r| r.source_wordlist_id).collect(),
        &ctx,
    )
    .await?;
    for q in &rows {
        let mut answer =
            serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
        if !pool
            .refresh(tx, q, &ctx, &mut answer, q.id, reverse)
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
) -> Result<bool, AppError> {
    if !is_list(answer) {
        return Ok(true);
    }
    let ctx: LearningContext =
        serde_json::from_value(run.settings_snapshot.clone()).map_err(AppError::internal)?;
    let mut pool = Pool::load(tx, vec![q.source_wordlist_id], &ctx).await?;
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
