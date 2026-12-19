//! Reuse the wordlist evidence, bounded compatible-set search and weighted
//! sampler. Only a verified example can admit another reading of the target.
use super::*;
use crate::{
    learning_tasks::question::structured::MeaningSelections, lexicon::published::PublishedContentV3,
};
use std::cmp::Reverse;

#[derive(Default)]
pub(super) struct Scope {
    private: bool,
    sub_pos: HashMap<Key, String>,
    contextual: HashSet<Key>,
}
impl Scope {
    pub(super) fn include(&mut self, entry: Uuid, doc: &PublishedContentV3) {
        for sense in doc.meanings.pos.iter().flat_map(|p| &p.senses) {
            if !sense.sub_pos.is_empty() {
                self.sub_pos
                    .insert((entry, sense.id), sense.sub_pos.clone());
            }
            if sense.depends_on_context {
                self.contextual.insert((entry, sense.id));
            }
        }
    }
    fn sub_pos(&self, r: &Row) -> Option<&String> {
        self.sub_pos.get(&(r.source.entry_id, r.source.sense_id))
    }
}

/// The ordinary whole-entry conflict rule would always reject two senses
/// of one word. Here the published example fixes the reading; both readings
/// still need distinct dictionary evidence and non-overlapping labels.
fn independent(a: &Ranked<'_>, b: &Ranked<'_>) -> bool {
    if a.row.source.sense_id == b.row.source.sense_id
        || meanings_overlap(&a.row.definition, &b.row.definition)
        || a.evidence.overlaps_positive(a.row, a.terms, b.row, b.terms)
        || b.evidence.overlaps_positive(b.row, b.terms, a.row, a.terms)
    {
        return false;
    }
    let Some((a_id, a_terms, a_gloss)) = a.evidence.review_reading(a.row, a.terms) else {
        return false;
    };
    let Some((b_id, b_terms, b_gloss)) = b.evidence.review_reading(b.row, b.terms) else {
        return false;
    };
    a_id != b_id
        && !a_gloss
            .iter()
            .any(|x| b_gloss.iter().any(|y| key_v1(x) == key_v1(y)))
        && !a
            .terms
            .iter()
            .chain(&a_terms)
            .chain([&a.row.definition])
            .any(|a| {
                b.terms
                    .iter()
                    .chain(&b_terms)
                    .chain([&b.row.definition])
                    .any(|b| reviewed_term_overlaps(a, b))
            })
}

impl Pool {
    pub(crate) async fn for_skills(
        tx: &mut Tx<'_>,
        sources: &[LearningSource],
        ctx: &LearningContext,
        selections: &MeaningSelections,
    ) -> Result<Self, AppError> {
        Self::for_members(
            tx,
            sources
                .iter()
                .map(|s| (s.wordlist_id, s.entry_id))
                .collect(),
            ctx,
            selections,
        )
        .await
    }

    pub(crate) async fn for_members(
        tx: &mut Tx<'_>,
        members: HashSet<Key>,
        ctx: &LearningContext,
        selections: &MeaningSelections,
    ) -> Result<Self, AppError> {
        let private: bool = sqlx::query_scalar(
            "SELECT nullif(current_setting('tsz.practice_run', true),'') IS NOT NULL",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let mut result = Self {
            skill_scope: Some(Scope {
                private,
                ..Default::default()
            }),
            members,
            selections: selections.iter().map(|(k, s)| (*k, s.0.clone())).collect(),
            ..Default::default()
        };
        sqlx::query(
            "SELECT id FROM dictionary.datasets WHERE status='active' ORDER BY id FOR SHARE",
        )
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let ids: Vec<_> = result
            .members
            .iter()
            .map(|s| s.1)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        result.extend(tx, &ids, ctx).await?;
        Ok(result)
    }

    pub(crate) fn skill_selection(
        &self,
        id: &crate::question_bank::dto::QuestionSource,
    ) -> Option<Row> {
        self.rows.iter().find(|r| r.source == *id).cloned()
    }

    pub(crate) fn private_skill(&self) -> bool {
        self.skill_scope.as_ref().is_some_and(|s| s.private)
    }

    pub(crate) fn skill_targets(&self, source: &LearningSource) -> Vec<Row> {
        self.rows
            .iter()
            .filter(|r| {
                r.source.entry_id == source.entry_id
                    && r.source.publication_id == source.publication_id
            })
            .cloned()
            .collect()
    }

    pub(crate) async fn skill_draw(
        &mut self,
        tx: &mut Tx<'_>,
        list: Uuid,
        ctx: &LearningContext,
        positive: &[Row],
        siblings: &HashSet<Uuid>,
        seed: Uuid,
    ) -> Result<Result<Vec<Row>, &'static str>, AppError> {
        let mut result = self.draw(list, positive, siblings, seed);
        if self.private_skill() {
            return Ok(result);
        }
        while matches!(result, Err("insufficient_distractors")) {
            let mut progressed = false;
            for pos in positive
                .iter()
                .map(|p| p.part_of_speech.as_str())
                .collect::<BTreeSet<_>>()
            {
                progressed |= self.supplement(tx, ctx, pos).await?;
            }
            if !progressed {
                break;
            }
            result = self.draw(list, positive, siblings, seed);
        }
        Ok(result)
    }

    fn draw(
        &self,
        list: Uuid,
        positive: &[Row],
        siblings: &HashSet<Uuid>,
        seed: Uuid,
    ) -> Result<Vec<Row>, &'static str> {
        let scope = self.skill_scope.as_ref().ok_or("target_ineligible")?;
        let target = positive.first().ok_or("target_ineligible")?;
        let ranked = |row| {
            let mut r = self.rank(row, list)?;
            if r.evidence.ambiguous_choice(row, r.terms) {
                return None;
            }
            r.display_length = display_length(row, false);
            Some(r)
        };
        let good: Vec<_> = positive
            .iter()
            .map(ranked)
            .collect::<Option<_>>()
            .ok_or("evidence_incomplete")?;
        for (i, r) in good.iter().enumerate() {
            if good[..i].iter().any(|p| !independent(p, r)) {
                return Err("overlapping_correct_options");
            }
        }
        let origin = |r: &Ranked<'_>| {
            if r.row.source.entry_id == target.source.entry_id {
                0
            } else if !r.local {
                3
            } else if scope.sub_pos(r.row).is_some_and(|sub| {
                positive.iter().any(|p| {
                    p.part_of_speech == r.row.part_of_speech && scope.sub_pos(p) == Some(sub)
                })
            }) {
                1
            } else {
                2
            }
        };
        let mut wrong = Vec::new();
        for row in &self.rows {
            let id = row.source.entry_id;
            if (!self.members.contains(&(list, id)) && !self.extras_ids.contains(&id))
                || !positive
                    .iter()
                    .any(|p| p.part_of_speech == row.part_of_speech)
                || scope.contextual.contains(&(id, row.source.sense_id))
                || self.selections.get(&(list, id)).is_some_and(|s| {
                    s.publication_id != row.source.publication_id
                        || !s.definition_ids.contains(&row.source.definition_id)
                })
            {
                continue;
            }
            let Some(mut r) = ranked(row) else {
                continue;
            };
            if id == target.source.entry_id {
                if positive.len() != 1
                    || !siblings.contains(&row.source.definition_id)
                    || !independent(&good[0], &r)
                {
                    continue;
                }
            } else if !good.iter().all(|p| p.compatible(&r)) {
                continue;
            }
            r.rank_score(&good, false);
            wrong.push(r);
        }
        wrong.sort_by_key(|r| {
            (
                origin(r),
                Reverse(r.contrast),
                Reverse(r.score),
                &r.row.candidate_ref,
            )
        });
        let n = if good.len() == 1 { 3 } else { 2 };
        let budget = if n == 3 {
            2001usize
                .checked_sub(option_cost(target))
                .ok_or("target_ineligible")?
        } else {
            0
        };
        let (choices, _) = feasible(wrong, n, budget, None).ok_or("insufficient_distractors")?;
        let mut rng = StdRng::from_seed(
            Sha256::new()
                .chain_update(seed.as_bytes())
                .chain_update(target.source.sense_id.as_bytes())
                .finalize()
                .into(),
        );
        let mut sample = SetSample::default();
        Combinations::new(&choices, n).visit(0, &mut Vec::new(), 0, budget, &mut |set| {
            let mut tiers = [0u8; 3];
            let mut weight = 0;
            for &i in set {
                let r = &choices[i];
                if let Some(count) = tiers.get_mut(origin(r)) {
                    *count += 1;
                }
                weight += r.score + u32::from(r.contrast) * 8;
            }
            sample.offer(set, Reverse(tiers), weight, &mut rng);
            false
        });
        if sample.choice.len() != n {
            return Err("insufficient_distractors");
        }
        Ok(sample
            .choice
            .into_iter()
            .map(|i| choices[i].row.clone())
            .collect())
    }
}
