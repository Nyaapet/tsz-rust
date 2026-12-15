//! Recognition feedback is scoped to one learner, cycle and reviewed publication.
//! It influences question selection, never writes mastery to a secondary sense.
use super::{SET_GRADING, *};
use crate::learning_tasks::question::{
    AnswerSnapshot, GRADING_VERSION, structured::MultiSelectSnapshot,
};
use sqlx::types::Json;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Diagnostic {
    structure: Option<Uuid>,
    missed: HashSet<Uuid>,
    repeated_wrong: HashSet<Uuid>,
}

impl Diagnostic {
    fn from_history(history: &[(MultiSelectSnapshot, Vec<String>)]) -> Self {
        let mut result = Self::default();
        let mut previously_selected = HashSet::new();
        for (index, (question, selected)) in history.iter().enumerate() {
            if index == 0 {
                result.structure = Some(question.structure_id);
            }
            for opt in &question.options {
                let picked = selected.contains(&opt.option_id);
                if index == 0 && opt.correct && !picked {
                    result.missed.insert(opt.source.sense_id);
                }
                if !opt.correct && picked && !previously_selected.insert(opt.source.sense_id) {
                    result.repeated_wrong.insert(opt.source.sense_id);
                }
            }
        }
        result
    }

    fn rank(&self, candidate: &MultiSelectSnapshot) -> (usize, usize, bool) {
        let missed = candidate
            .options
            .iter()
            .filter(|o| o.correct && self.missed.contains(&o.source.sense_id))
            .count();
        let repeated = candidate
            .options
            .iter()
            .filter(|o| !o.correct && self.repeated_wrong.contains(&o.source.sense_id))
            .count();
        (
            missed,
            repeated,
            self.structure
                .is_some_and(|old| old != candidate.structure_id),
        )
    }
}

/// Keep existing due/new precedence. A recently missed *secondary* sense wins a tie
/// among eligible units of the same word; the exercise still covers only its primary unit.
pub async fn eligible_structured(
    tx: &mut Tx<'_>,
    cycle: Uuid,
    day: NaiveDate,
) -> Result<Vec<Uuid>, AppError> {
    sqlx::query_scalar(
        "WITH latest AS (
            SELECT DISTINCT ON (q.entry_id,q.publication_id) q.entry_id,q.publication_id,
                   q.answer_snapshot->'multi_select'->'options' AS opts, a.is_correct, a.submitted_answer
            FROM learning_questions q JOIN learning_answers a ON a.question_id=q.id
            WHERE q.cycle_id=$1 AND q.practice_kind<>'retry' AND a.grading_version=$3
            ORDER BY q.entry_id,q.publication_id,a.accepted_at DESC,a.id DESC
        ), missed AS (
            SELECT DISTINCT l.entry_id,l.publication_id,(opt#>>'{source,sense_id}')::uuid AS sense_id
            FROM latest l, jsonb_array_elements(l.opts) opt WHERE NOT l.is_correct AND (opt->>'correct')::boolean
              AND NOT (CASE WHEN l.submitted_answer=$4 THEN '[]'::jsonb ELSE l.submitted_answer::jsonb END ? (opt->>'option_id'))
              AND l.submitted_answer<>$4
        )
        SELECT u.id FROM learning_cycle_units u LEFT JOIN missed m USING(entry_id,publication_id,sense_id)
        WHERE u.cycle_id=$1 AND (u.covered_answer_id IS NULL OR (u.practice_next_day<=$2 AND u.practice_last_day<$2))
        ORDER BY (u.covered_answer_id IS NULL),u.practice_next_day NULLS LAST,(m.sense_id IS NULL),u.position")
        .bind(cycle).bind(day).bind(SET_GRADING).bind(UNKNOWN).fetch_all(&mut **tx).await.map_err(AppError::internal)
}

#[derive(sqlx::FromRow)]
struct Attempt {
    id: Uuid,
    snapshot: Json<AnswerSnapshot>,
    prior_kind: Option<String>,
    prior_correct: Option<bool>,
    hint_seen: Option<bool>,
}

fn prefer_spelling(row: &Attempt) -> bool {
    match row.prior_kind.as_deref() {
        Some(SET_GRADING | crate::question_bank::learning::GRADING) => {
            row.prior_correct == Some(true)
        }
        Some(GRADING_VERSION) => row.hint_seen == Some(true) || row.prior_correct == Some(false),
        _ => false,
    }
}

/// Materialize only the new attempt; the cycle template and previous feedback stay frozen.
pub async fn prepare_review(
    tx: &mut Tx<'_>,
    run: Uuid,
    allow_spelling: bool,
) -> Result<(), AppError> {
    let rows=sqlx::query_as::<_,Attempt>(
        "SELECT q.id, q.answer_snapshot AS snapshot, prior.grading_version AS prior_kind, prior.is_correct AS prior_correct, prior.spelling_hint_seen AS hint_seen
         FROM learning_questions q LEFT JOIN LATERAL (
            SELECT a.grading_version,a.is_correct,EXISTS(SELECT FROM learning_question_spelling_hints h WHERE h.question_id=p.id) AS spelling_hint_seen FROM learning_questions p JOIN learning_answers a ON a.question_id=p.id
            WHERE p.cycle_unit_id=q.cycle_unit_id AND p.run_id<>q.run_id AND p.practice_kind<>'retry'
              AND q.practice_kind='review' AND p.publication_id=q.publication_id
              AND p.prompt_snapshot=q.prompt_snapshot AND p.answer_snapshot->'keys'=q.answer_snapshot->'keys'
            ORDER BY a.accepted_at DESC,a.id DESC LIMIT 1
         ) prior ON true WHERE q.run_id=$1 ORDER BY q.position")
        .bind(run).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let history=sqlx::query_as::<_,(Uuid,Json<MultiSelectSnapshot>,String)>(
        "SELECT cur.id, hist.multi, hist.submitted_answer FROM learning_questions cur JOIN LATERAL (
            SELECT p.answer_snapshot->'multi_select' AS multi,a.submitted_answer,a.accepted_at,a.id FROM learning_questions p JOIN learning_answers a ON a.question_id=p.id
            WHERE p.cycle_id=cur.cycle_id AND p.entry_id=cur.entry_id AND p.publication_id=cur.publication_id AND p.run_id<>cur.run_id
              AND p.practice_kind<>'retry' AND a.grading_version=$2
            ORDER BY a.accepted_at DESC,a.id DESC LIMIT 3
         ) hist ON true WHERE cur.run_id=$1 AND cur.practice_kind='review' ORDER BY cur.id,hist.accepted_at DESC,hist.id DESC")
        .bind(run).bind(SET_GRADING).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let mut previous = HashMap::<_, Vec<_>>::new();
    for (id, Json(multi), raw) in history {
        if raw == UNKNOWN {
            continue;
        }
        previous.entry(id).or_default().push((
            multi,
            serde_json::from_str(&raw).map_err(AppError::internal)?,
        ));
    }
    let refs: HashSet<_> = rows
        .iter()
        .flat_map(|r| &r.snapshot.multi_select_variants)
        .flat_map(|m| &m.options)
        .map(|o| o.source.publication_id)
        .collect();
    let allowed: HashSet<Uuid> = if refs.is_empty() {
        HashSet::new()
    } else {
        sqlx::query_scalar("SELECT publication_id FROM private_practice.current_publications WHERE is_next AND teaching_eligible AND publication_id=ANY($1)")
            .bind(refs.into_iter().collect::<Vec<_>>()).fetch_all(&mut **tx).await.map_err(AppError::internal)?.into_iter().collect()
    };
    let mut ids = Vec::new();
    let mut updated = Vec::new();
    let policy = crate::learning_tasks::question::structured::curated::Policy::load(tx).await?;
    for row in rows {
        let spelling = allow_spelling && row.snapshot.form_spelling && prefer_spelling(&row);
        let mut snap = row.snapshot.0;
        let variants = std::mem::take(&mut snap.multi_select_variants);
        if spelling {
            snap.multi_select = None;
            snap.choice = None;
        } else if let Some(mut selected) = snap.multi_select.take() {
            if let Some(history) = previous.get(&row.id) {
                let diagnostic = Diagnostic::from_history(history);
                for alt in variants {
                    if alt
                        .options
                        .iter()
                        .all(|o| allowed.contains(&o.source.publication_id))
                        && policy.allows(&alt, true)
                        && diagnostic.rank(&alt) > diagnostic.rank(&selected)
                    {
                        selected = alt;
                    }
                }
            }
            selected.shuffle();
            snap.multi_select = Some(selected);
        } else if variants.is_empty() {
            continue;
        }
        ids.push(row.id);
        updated.push(Json(snap));
    }
    if !ids.is_empty() {
        sqlx::query("UPDATE learning_questions q SET answer_snapshot=v.snapshot FROM unnest($2::uuid[],$3::jsonb[]) AS v(id,snapshot) WHERE q.run_id=$1 AND q.id=v.id")
            .bind(run).bind(ids).bind(updated).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        learning_tasks::question::structured::MultiSelectOption, question_bank::dto::QuestionSource,
    };

    fn exercise(structure: u128, senses: &[(u128, bool)]) -> MultiSelectSnapshot {
        MultiSelectSnapshot {
            list_scoped: false,
            evidence: None,
            structure_id: Uuid::from_u128(structure),
            prompt: "word".into(),
            highlight_start: 0,
            highlight_end: 4,
            options: senses
                .iter()
                .map(|(id, correct)| MultiSelectOption {
                    option_id: id.to_string(),
                    definition: id.to_string(),
                    source: QuestionSource {
                        entry_id: Uuid::nil(),
                        publication_id: Uuid::nil(),
                        pos_id: Uuid::nil(),
                        sense_id: Uuid::from_u128(*id),
                        definition_id: Uuid::from_u128(*id),
                        form_id: Uuid::nil(),
                    },
                    correct: *correct,
                })
                .collect(),
        }
    }

    #[test]
    fn prefers_a_different_frame_that_addresses_the_observed_mistakes() {
        let original = exercise(10, &[(1, true), (2, true), (3, false), (4, false)]);
        let selected = vec!["1".to_owned(), "3".to_owned()];
        let once = Diagnostic::from_history(&[(original.clone(), selected.clone())]);
        assert_eq!(once.missed, HashSet::from([Uuid::from_u128(2)]));
        assert!(once.repeated_wrong.is_empty());
        let twice = Diagnostic::from_history(&[
            (original.clone(), selected.clone()),
            (original.clone(), selected),
        ]);
        let alternate = exercise(20, &[(1, true), (2, true), (3, false), (5, false)]);
        let unrelated = exercise(30, &[(1, true), (6, true), (7, false), (8, false)]);
        assert!(twice.rank(&alternate) > twice.rank(&original));
        assert!(twice.rank(&original) > twice.rank(&unrelated));
        assert_eq!(twice.repeated_wrong, HashSet::from([Uuid::from_u128(3)]));
    }
}
