//! One bounded projection for large batches. The same recall order and page
//! boundaries matter because the ranking loop can stop after a complete page.
use super::*;

#[derive(sqlx::FromRow)]
struct Row {
    #[sqlx(flatten)]
    candidate: IndexedCandidate,
    term: String,
    pos: String,
}

struct OptionRow {
    candidate: Arc<IndexedCandidate>,
    term: String,
    domains: Vec<String>,
}

pub(super) struct Catalogue(HashMap<String, Vec<OptionRow>>);

impl Catalogue {
    pub(super) async fn load(
        tx: &mut Tx<'_>,
        level: &str,
        profile: &str,
    ) -> Result<Option<Self>, AppError> {
        const LIMIT: i64 = 8192;
        // Avoid decoding thousands of unused rows when the indexed SQL
        // pagination path is required for a large teaching catalogue.
        let large: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM learning_source.next_choice_candidates
              WHERE answer_profile=$1 AND level = ANY(public.cefr_levels_through($2)) OFFSET $3)",
        )
        .bind(profile)
        .bind(level)
        .bind(LIMIT)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if large {
            return Ok(None);
        }
        let mut rows: Vec<Row> = sqlx::query_as(
            "SELECT c.entry_id,c.publication_id,c.pos_id,c.sense_id,c.definition_id,c.form_id,
                    c.spelling,c.accepted_keys,c.definition_keys,c.level,
                    lexicon.question_candidate_key_v1(c.spelling) AS term,c.part_of_speech AS pos
             FROM learning_source.choice_candidates c
             WHERE c.archived_at IS NULL AND c.teaching_eligible AND c.answer_profile=$1
               AND c.level = ANY(public.cefr_levels_through($2)) AND EXISTS (SELECT FROM learning_source.identities i WHERE i.next_id=c.entry_id)
             LIMIT $3"
        ).bind(profile).bind(level).bind(LIMIT+1).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        if rows.len() > LIMIT as usize {
            return Ok(None);
        }
        rows.sort_unstable_by_key(|row| cursor(&row.candidate));
        let terms: HashSet<_> = rows.iter().map(|r| r.term.as_str()).collect();
        let domains: Vec<(String, String, Vec<String>)> = sqlx::query_as(
            "SELECT sem.normalized_term,sem.pos,sem.domains FROM dictionary.choice_semantics sem
             JOIN dictionary.datasets d ON d.id=sem.dataset_id
             WHERE d.status='active' AND sem.normalized_term=ANY($1)",
        )
        .bind(terms.into_iter().collect::<Vec<_>>())
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let mut by_term = HashMap::new();
        for (term, pos, values) in domains {
            by_term
                .entry((term, pos))
                .or_insert_with(Vec::new)
                .extend(values);
        }
        let mut by_pos = HashMap::new();
        for Row {
            mut candidate,
            term,
            pos,
        } in rows
        {
            candidate.features.spelling_key = key_v1(&candidate.spelling);
            let domains = by_term
                .get(&(term.clone(), pos.clone()))
                .cloned()
                .unwrap_or_default();
            by_pos.entry(pos).or_insert_with(Vec::new).push(OptionRow {
                candidate: Arc::new(candidate),
                term,
                domains,
            });
        }
        Ok(Some(Self(by_pos)))
    }

    pub(super) fn extend(&self, key: &Recall, page: &mut PageCache) {
        let rows = self.0.get(&key.pos).map(Vec::as_slice).unwrap_or_default();
        let start = page.after.map_or(0, |after| {
            rows.partition_point(|r| cursor(&r.candidate) <= after)
        });
        let mut count = 0;
        for row in &rows[start..] {
            if row.candidate.definition_keys.contains(&key.definition) {
                continue;
            }
            if !key.related.is_empty() {
                if key.related.binary_search(&row.term).is_err() {
                    continue;
                }
            } else if !key.domains.is_empty()
                && !row
                    .domains
                    .iter()
                    .any(|d| key.domains.binary_search(d).is_ok())
            {
                continue;
            }
            page.rows.push(row.candidate.clone());
            count += 1;
            if count == PAGE_SIZE {
                page.after = Some(cursor(&row.candidate));
                return;
            }
        }
        page.exhausted = true;
    }
}

fn cursor(c: &IndexedCandidate) -> [Uuid; 5] {
    [c.entry_id, c.pos_id, c.sense_id, c.definition_id, c.form_id]
}
