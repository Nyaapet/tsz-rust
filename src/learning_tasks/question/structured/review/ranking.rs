//! A rank is a preference over an exact, already validated public shortlist.
//! It never supplies a new definition or an approval. The same inputs are
//! re-projected when the preview is used, on a new run and on a fresh retry.
use super::*;

pub(super) const RANK_VERSION: &str = "wordlist-rank-v1";

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RankInput {
    pub reverse: bool,
    pub candidates: Vec<Approval>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::learning_tasks::question::structured) struct RankOrder {
    pub ordered_ids: Vec<String>,
    pub suitable_count: usize,
}

impl RankOrder {
    pub fn valid(&self, count: usize) -> bool {
        (2..=12).contains(&count)
            && self.ordered_ids.len() == count
            && self.suitable_count <= count
            && (1..=count).all(|i| self.ordered_ids.contains(&format!("C{i:02}")))
    }

    pub fn consensus(first: Self, second: Self, count: usize) -> Option<Self> {
        if !first.valid(count) || !second.valid(count) {
            return None;
        }
        let mut scored = Vec::with_capacity(count);
        for (i, id) in first.ordered_ids.into_iter().enumerate() {
            let j = second.ordered_ids.iter().position(|v| v == &id)?;
            let preferred = i < first.suitable_count && j < second.suitable_count;
            scored.push((!preferred, i + j, i.max(j), id));
        }
        scored.sort_unstable();
        Some(Self {
            suitable_count: scored.iter().take_while(|row| !row.0).count(),
            ordered_ids: scored.into_iter().map(|r| r.3).collect(),
        })
    }

    fn weights(&self, candidates: &[&QuestionCandidate]) -> HashMap<QuestionSource, u32> {
        if !self.valid(candidates.len()) {
            return HashMap::new();
        }
        let mut result = HashMap::new();
        for (rank, id) in self.ordered_ids.iter().enumerate() {
            let index = id[1..].parse::<usize>().expect("validated candidate id") - 1;
            // Even a low-ranked safe item can be needed for a compatible set.
            let quality = if rank < self.suitable_count { 3 } else { 1 };
            result.insert(
                candidates[index].source.clone(),
                quality * (candidates.len() - rank) as u32,
            );
        }
        result
    }
}

impl WordlistQueue {
    pub(crate) async fn ranking(
        &mut self,
        tx: &mut Tx<'_>,
        rows: &[QuestionCandidate],
        candidates: &[&QuestionCandidate],
        level: &str,
        reverse: bool,
        prepare: bool,
    ) -> Result<HashMap<QuestionSource, u32>, AppError> {
        let Some(first) = rows.first() else {
            return Ok(HashMap::new());
        };
        if !(2..=12).contains(&candidates.len())
            || rows.len() > 3
            || rows
                .iter()
                .any(|p| p.part_of_speech != first.part_of_speech)
            || rows
                .iter()
                .chain(candidates.iter().copied())
                .any(|r| !within(&r.definition, 1000) || !within(&r.spelling, 255))
        {
            return Ok(HashMap::new());
        }
        let generation:Option<i64>=sqlx::query_scalar(
          "SELECT wordlist_archive_generation FROM learning_source.next_entries
           WHERE id=$1 AND current_publication_id=$2 AND teaching_eligible AND nullif(current_setting('tsz.practice_run',true),'') IS NULL")
          .bind(first.source.entry_id).bind(first.source.publication_id).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
        let Some(archive_generation) = generation else {
            return Ok(HashMap::new());
        };
        let others: BTreeSet<_> = first
            .other_definitions
            .iter()
            .filter(|d| !rows.iter().any(|r| r.definition == **d))
            .cloned()
            .collect();
        if others.len() > 32 || others.iter().any(|s| !within(s, 1000)) {
            return Ok(HashMap::new());
        }
        let contrast = super::super::contrast::Contrast::open(tx).await?;
        let mut positives: Vec<_> = rows
            .iter()
            .map(|r| Positive {
                source: r.source.clone(),
                definition: r.definition.clone(),
                visible: true,
            })
            .collect();
        positives.sort_by_key(|p| p.source.definition_id);
        let context = Context {
            version: RANK_VERSION.into(),
            wordlist: true,
            entry_id: first.source.entry_id,
            publication_id: first.source.publication_id,
            archive_generation,
            evidence_revision: evidence_revision(tx, contrast.revision()).await?,
            structure_id: positives[0].source.definition_id,
            word: first.spelling.clone(),
            prompt: first.spelling.clone(),
            part_of_speech: first.part_of_speech.clone(),
            profile: first.answer_profile.clone(),
            level: level.to_owned(),
            positives,
            other_meanings: others.into_iter().collect(),
            ranking: Some(RankInput {
                reverse,
                candidates: candidates
                    .iter()
                    .map(|c| Approval {
                        source: c.source.clone(),
                        fingerprint: c.content_fingerprint.clone(),
                    })
                    .collect(),
            }),
        };
        let key = context.key()?;
        let saved=sqlx::query_as::<_,(Option<Json<Outcome>>,bool,bool)>(
           "SELECT result,pending, attempts=$2 AND NOT recovered_after_cooldown
            AND available_at<=statement_timestamp() AND (leased_until IS NULL OR leased_until<=statement_timestamp())
            FROM learning_source.multiselect_review_jobs WHERE cache_key=$1")
           .bind(&key).bind(MAX_ATTEMPTS).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
        match saved {
            Some((
                Some(Json(Outcome {
                    ranking: Some(order),
                    paused: false,
                    ..
                })),
                false,
                _,
            )) => return Ok(order.weights(candidates)),
            None | Some((_, true, true)) if prepare && self.0.len() < 8 => {
                self.0.entry(key).or_insert(Preparation {
                    context,
                    units: vec![],
                    refresh: None,
                });
            }
            _ => {}
        }
        Ok(HashMap::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn order(rows: &[&str], count: usize) -> RankOrder {
        RankOrder {
            ordered_ids: rows.iter().map(|s| s.to_string()).collect(),
            suitable_count: count,
        }
    }

    #[test]
    fn rankings_are_complete_and_symmetric() {
        let a = order(&["C02", "C01", "C03"], 2);
        let b = order(&["C03", "C02", "C01"], 2);
        let result = RankOrder::consensus(a.clone(), b.clone(), 3).unwrap();
        assert_eq!(result.suitable_count, 1);
        assert_eq!(result.ordered_ids[0], "C02");
        assert_eq!(
            RankOrder::consensus(b.clone(), a.clone(), 3)
                .unwrap()
                .ordered_ids,
            result.ordered_ids
        );
        for invalid in [
            order(&["C01", "C02"], 2),
            order(&["C01", "C01", "C03"], 2),
            order(&["C00", "C02", "C01"], 1),
            order(&["C01", "C02", "C03"], 4),
        ] {
            assert!(RankOrder::consensus(a.clone(), invalid, 3).is_none());
        }
    }
}
