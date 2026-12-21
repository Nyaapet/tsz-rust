//! Read-only published material for offline multiple-choice review.

use crate::{
    error::AppError,
    learning_tasks::repository::Tx,
    platform::text::key_v1,
    question_bank::{
        dto::{QuestionCandidate, QuestionSource},
        source,
    },
};
use serde::Serialize;
use sqlx::types::Json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;

pub(super) const CANDIDATE_LIMIT: usize = 12;

#[derive(Serialize)]
struct RecallGroup {
    ord: i32,
    heads: BTreeSet<String>,
    grams: BTreeSet<String>,
}

fn group_terms(ord: i32, phrases: &[(String, String)]) -> RecallGroup {
    let mut group = RecallGroup {
        ord,
        heads: BTreeSet::new(),
        grams: BTreeSet::new(),
    };
    for (en, zh) in phrases.iter().take(8) {
        if en.chars().count() > 120 || zh.chars().count() > 120 {
            continue;
        }
        let en = key_v1(en);
        let en = en.strip_prefix("to ").unwrap_or(&en);
        let head = en.split_whitespace().next().unwrap_or_default();
        let head = head.trim_matches(|ch: char| !ch.is_ascii_alphabetic());
        if head.len() >= 2
            && !matches!(
                head,
                "do" | "have" | "make" | "get" | "be" | "the" | "an" | "to"
            )
        {
            group.heads.insert(head.to_owned());
        }
        let zh = key_v1(zh);
        for segment in zh.split(
            |ch: char| !matches!(ch as u32, 0x3400..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x2fa1f),
        ) {
            let chars: Vec<_> = segment.chars().collect();
            for gram in chars.windows(2) {
                let gram: String = gram.iter().collect();
                if !matches!(
                    gram.as_str(),
                    "表示"
                        | "某事"
                        | "某种"
                        | "某物"
                        | "某人"
                        | "过程"
                        | "用来"
                        | "例如"
                        | "以及"
                        | "进行"
                        | "一种"
                        | "开始"
                        | "作用"
                        | "方式"
                        | "通常"
                ) {
                    group.grams.insert(gram);
                }
            }
        }
    }
    group
}

/// Each query group is a distinct use of the target, not an authority on meaning.
pub(super) async fn recall_candidates(
    tx: &mut Tx<'_>,
    profile: &str,
    level: &str,
    part_of_speech: &str,
    excluded_entry: Uuid,
    query_groups: &[Vec<(String, String)>],
) -> Result<Vec<QuestionCandidate>, AppError> {
    source::validate_context(level, profile)?;
    let groups: Vec<_> = query_groups
        .iter()
        .take(8)
        .enumerate()
        .map(|(i, group)| group_terms(i as i32, group))
        .filter(|g| !g.heads.is_empty() || !g.grams.is_empty())
        .collect();
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let hits: Vec<(i32, Json<QuestionSource>)> = sqlx::query_as(
        "SELECT q.ord, jsonb_build_object(
            'entry_id', hit.entry_id, 'publication_id', hit.publication_id,
            'pos_id', hit.pos_id, 'sense_id', hit.sense_id,
            'definition_id', hit.definition_id, 'form_id', hit.form_id
         )
         FROM jsonb_to_recordset($5) q(ord integer, heads text[], grams text[])
         CROSS JOIN LATERAL (
            SELECT ranked.*
            FROM (
                SELECT DISTINCT ON (scored.entry_id) scored.*
                FROM (
                    SELECT c.entry_id, c.publication_id, c.pos_id, c.sense_id,
                           c.definition_id, c.form_id,
                           CASE WHEN lexicon.question_candidate_key_v1(c.spelling) = ANY(q.heads)
                                THEN 8 ELSE 0 END
                           + (SELECT count(*) FROM unnest(
                                learning_source.structured_gloss_fragments(ARRAY[c.definition])
                              ) AS g(gram) WHERE g.gram = ANY(q.grams)) AS score
                    FROM learning_source.next_choice_candidates c
                    JOIN learning_source.next_entries e
                      ON e.id = c.entry_id AND e.current_publication_id = c.publication_id
                    WHERE c.answer_profile = $1 AND c.level = ANY(public.cefr_levels_through($2)) AND c.part_of_speech = $3
                      AND c.entry_id <> $4 AND e.teaching_eligible
                      AND char_length(c.definition) <= 1000 AND char_length(c.spelling) <= 255
                      AND (
                          lexicon.question_candidate_key_v1(c.spelling) = ANY(q.heads)
                          OR learning_source.structured_gloss_fragments(c.definition_keys) && q.grams
                      )
                ) scored
                WHERE scored.score > 0
                ORDER BY scored.entry_id, scored.score DESC, scored.sense_id,
                         scored.definition_id, scored.form_id
            ) ranked
            ORDER BY ranked.score DESC, ranked.entry_id, ranked.sense_id,
                     ranked.definition_id, ranked.form_id
            LIMIT $6
         ) AS hit
         ORDER BY q.ord, hit.score DESC, hit.entry_id, hit.sense_id, hit.definition_id, hit.form_id",
    )
    .bind(profile)
    .bind(level)
    .bind(part_of_speech)
    .bind(excluded_entry)
    .bind(Json(groups))
    .bind(CANDIDATE_LIMIT as i64)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut grouped = BTreeMap::<i32, Vec<QuestionSource>>::new();
    for (group, Json(key)) in hits {
        grouped.entry(group).or_default().push(key);
    }
    let entries: Vec<_> = grouped
        .values()
        .flatten()
        .map(|s| s.entry_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let projected: HashMap<_, _> = source::candidates(tx, &entries, level, profile)
        .await?
        .into_iter()
        .map(|row| (row.source.clone(), row))
        .collect();

    // Walk the best surviving candidate from every group before taking a second
    // candidate from any group, sharing one entry-level deduplication set.
    let mut queues: Vec<_> = grouped.into_values().map(Vec::into_iter).collect();
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    while result.len() < CANDIDATE_LIMIT {
        let previous = result.len();
        for queue in &mut queues {
            let next = queue
                .filter_map(|key| projected.get(&key))
                .find(|candidate| seen.insert(candidate.source.entry_id));
            if let Some(candidate) = next {
                result.push(candidate.clone());
                if result.len() == CANDIDATE_LIMIT {
                    break;
                }
            }
        }
        if result.len() == previous {
            break;
        }
    }
    Ok(result)
}

/// These examples belong to the current frozen sense and only support the review.
pub(super) async fn examples_for(
    tx: &mut Tx<'_>,
    sources: &[QuestionSource],
    profile: &str,
) -> Result<HashMap<(Uuid, Uuid), String>, AppError> {
    let locale = match profile {
        "BrE" => "en-GB",
        "AmE" => "en-US",
        _ => return Ok(HashMap::new()),
    };
    if sources.is_empty() {
        return Ok(HashMap::new());
    }
    let examples: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "WITH requested AS (
             SELECT DISTINCT entry_id, publication_id, pos_id, sense_id
             FROM jsonb_to_recordset($1)
               AS source(entry_id uuid, publication_id uuid, pos_id uuid, sense_id uuid)
         )
         SELECT r.publication_id, r.sense_id, example.body
         FROM requested r
         JOIN learning_source.next_entries e
           ON e.id = r.entry_id AND e.current_publication_id = r.publication_id
         JOIN lexicon_next.publications p
           ON p.id = r.publication_id AND p.entry_id = r.entry_id
         CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{draft,senses}') AS s(sense)
         CROSS JOIN LATERAL (
             SELECT btrim(v.variant#>>'{content,text}') AS body
             FROM jsonb_array_elements(p.snapshot->'sentence_resources') AS sr(sentence)
             CROSS JOIN LATERAL jsonb_array_elements(sr.sentence#>'{draft,variants}') AS v(variant)
             CROSS JOIN LATERAL (
                 SELECT bool_or(a.annotation#>>'{target,target_pos_id}' = r.pos_id::text
                            AND a.annotation#>>'{target,target_sense_id}' = r.sense_id::text
                        ) AS confirmed,
                        bool_or(a.annotation#>>'{target,target_pos_id}' IS DISTINCT FROM r.pos_id::text
                            OR a.annotation#>>'{target,target_sense_id}' IS DISTINCT FROM r.sense_id::text
                        ) AS conflicting
                 FROM jsonb_array_elements(
                     coalesce(nullif(v.variant->'associations','null'::jsonb),'[]'::jsonb)
                 ) AS a(annotation)
                 WHERE a.annotation#>>'{target,state}' = 'linked'
                   AND coalesce(a.annotation#>>'{target,target_source}','lexicon_next') <> 'v3'
                   AND a.annotation#>>'{target,target_entry_id}' = r.entry_id::text
             ) AS affiliation
             WHERE coalesce(s.sense->'sentence_ids','[]'::jsonb) ? (sr.sentence->>'id')
               AND v.variant->>'locale' IN ($2, 'en')
               AND char_length(btrim(v.variant#>>'{content,text}')) BETWEEN 3 AND 500
               AND NOT coalesce(affiliation.conflicting, false)
             ORDER BY coalesce(affiliation.confirmed, false) DESC,
                      (v.variant->>'locale' = $2) DESC, sr.sentence->>'id', v.variant->>'id'
             LIMIT 1
         ) AS example
         WHERE e.teaching_eligible AND s.sense->>'id' = r.sense_id::text",
    )
    .bind(Json(sources))
    .bind(locale)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(examples
        .into_iter()
        .map(|(publication, sense, text)| ((publication, sense), text))
        .collect())
}

/// Prove that the complete current example text belongs to a single published meaning.
/// Candidate sources include every meaning of the entry, including the other POS.
pub(super) async fn unique_example_meaning(
    tx: &mut Tx<'_>,
    sources: &[QuestionSource],
    profile: &str,
    text: &str,
) -> Result<Option<Uuid>, AppError> {
    let locale = match profile {
        "AmE" => "en-US",
        "BrE" => "en-GB",
        _ => return Ok(None),
    };
    let rows: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT (s.sense->>'id')::uuid, bool_or(EXISTS (
             SELECT 1 FROM jsonb_array_elements(
               coalesce(nullif(v.variant->'associations','null'::jsonb),'[]'::jsonb)
             ) a(annotation)
             WHERE a.annotation#>>'{target,state}'='linked'
               AND coalesce(a.annotation#>>'{target,target_source}','lexicon_next') <> 'v3'
               AND a.annotation#>>'{target,target_entry_id}'=r.entry_id::text
               AND (a.annotation#>>'{target,target_sense_id}' IS DISTINCT FROM r.sense_id::text
                 OR a.annotation#>>'{target,target_pos_id}' IS DISTINCT FROM r.pos_id::text)
         ))
         FROM jsonb_to_recordset($1) r(entry_id uuid,publication_id uuid,pos_id uuid,sense_id uuid)
         JOIN learning_source.next_entries e ON e.id=r.entry_id
           AND e.current_publication_id=r.publication_id AND e.teaching_eligible
         JOIN lexicon_next.publications p ON p.id=r.publication_id AND p.entry_id=r.entry_id
         CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{draft,senses}') s(sense)
         CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'sentence_resources') sr(sentence)
         CROSS JOIN LATERAL jsonb_array_elements(sr.sentence#>'{draft,variants}') v(variant)
         WHERE s.sense->>'id'=r.sense_id::text
           AND coalesce(s.sense->'sentence_ids','[]'::jsonb) ? (sr.sentence->>'id')
           AND v.variant->>'locale' IN ('en',$2)
           AND btrim(v.variant#>>'{content,text}')=$3
         GROUP BY s.sense->>'id'",
    )
    .bind(Json(sources))
    .bind(locale)
    .bind(text)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(match rows.as_slice() {
        [(sense, false)] => Some(*sense),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_uses_action_heads_and_specific_contiguous_chinese_fragments() {
        let group = group_terms(
            0,
            &[
                ("To water after sowing.".into(), "播后浇水".into()),
                ("Do something".into(), "进行；某事".into()),
                ("cut the peppers".into(), "辣椒、切开".into()),
            ],
        );
        assert_eq!(group.heads, BTreeSet::from(["cut".into(), "water".into()]));
        assert!(group.grams.contains("浇水"));
        assert!(group.grams.contains("切开"));
        assert!(!group.grams.contains("椒切"));
        assert!(!group.grams.contains("进行"));
        assert!(!group.grams.contains("某事"));
    }
}
