//! Project only already-authorized choices from the exact publications used to grade them.
use super::{
    dto::*,
    question::AnswerSnapshot,
    repository::{QuestionRow, Tx},
};
use crate::{
    error::AppError,
    question_bank::dto::{QuestionCandidate, QuestionSource},
};
use std::collections::HashMap;
use uuid::Uuid;

pub(super) fn for_client(items: &mut [LearningQuestion], headers: &axum::http::HeaderMap) {
    if !capable(headers) {
        for item in items {
            legacy(item);
        }
    }
}

pub(super) fn capable(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|v| matches!(v.trim(), "practice-display-v1" | "skill-text-v1"))
        })
}

pub(super) fn legacy(view: &mut LearningQuestion) {
    if let Some(choice) = &mut view.meaning_choice {
        choice.usage = None;
        for o in &mut choice.options {
            o.pos_label = None;
        }
    }
    if let Some(multi) = &mut view.multi_select {
        for o in &mut multi.options {
            o.pos_label = None;
        }
    }
}

#[derive(sqlx::FromRow)]
struct Detail {
    publication: Uuid,
    sense: Uuid,
    definition: Uuid,
    label: Option<String>,
    structure: Option<Uuid>,
    variants: Option<serde_json::Value>,
}

type Key = (Uuid, Uuid, Uuid);
fn key(source: &QuestionSource) -> Key {
    (source.publication_id, source.sense_id, source.definition_id)
}

async fn details(
    tx: &mut Tx<'_>,
    sources: &[QuestionSource],
) -> Result<HashMap<Key, Detail>, AppError> {
    if sources.is_empty() {
        return Ok(HashMap::new());
    }
    let rows=sqlx::query_as::<_,Detail>(r#"
    WITH requested AS (
      SELECT DISTINCT * FROM jsonb_to_recordset($1) AS r(entry_id uuid,publication_id uuid,sense_id uuid,definition_id uuid)
    )
    SELECT p.id AS publication, r.sense_id AS sense, r.definition_id AS definition,
           COALESCE(sub.code || ' ' || sub.name_zh,pos.short_name_zh) AS label,
           (g->>'id')::uuid AS structure,g->'variants' AS variants
    FROM requested r
    JOIN lexicon_next.publications p ON p.id=r.publication_id AND p.entry_id=r.entry_id
    JOIN LATERAL jsonb_array_elements(p.snapshot#>'{draft,senses}') s ON s->>'id'=r.sense_id::text
    JOIN LATERAL jsonb_array_elements(s->'definitions') d ON d->>'id'=r.definition_id::text
    LEFT JOIN catalog.parts_of_speech pos ON pos.code=s->>'part_of_speech'
    LEFT JOIN catalog.sub_parts_of_speech sub ON sub.part_of_speech_id=pos.id AND sub.code=s->>'sub_pos'
    LEFT JOIN LATERAL jsonb_array_elements(p.snapshot#>'{draft,grammar_structures}') g
        ON g->>'id'=d->>'grammar_structure_id' AND g->>'part_of_speech'=s->>'part_of_speech'
    "#).bind(sqlx::types::Json(sources)).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    Ok(rows
        .into_iter()
        .map(|d| ((d.publication, d.sense, d.definition), d))
        .collect())
}

fn usage(target: &QuestionCandidate, detail: &Detail) -> Option<(Uuid, LearningUsage)> {
    let locale = if target.answer_profile == "AmE" {
        "en-US"
    } else {
        "en-GB"
    };
    let variants = detail.variants.as_ref()?.as_array()?;
    let variant = [locale, "en"]
        .into_iter()
        .find_map(|l| variants.iter().find(|v| v["locale"] == l))?;
    let text = variant["content"]["text"].as_str()?.trim();
    let word = target.spelling.trim();
    if word.is_empty() || text.len() == word.len() || text.chars().count() > 500 {
        return None;
    }
    let folded = text.to_ascii_lowercase();
    let boundary = |c: char| c.is_alphanumeric() || matches!(c, '\'' | '’' | '-' | '_');
    let needle = word.to_ascii_lowercase();
    let mut matches = folded.match_indices(&needle).filter(|(start, _)| {
        !text[..*start].chars().next_back().is_some_and(boundary)
            && !text[start + word.len()..]
                .chars()
                .next()
                .is_some_and(boundary)
    });
    let (at, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let start = text[..at].chars().count();
    Some((
        detail.structure?,
        LearningUsage {
            is_sentence: None,
            text: text.to_owned(),
            highlight_start: start,
            highlight_end: start + word.chars().count(),
        },
    ))
}

pub(super) async fn audio_usage(
    tx: &mut Tx<'_>,
    target: &QuestionCandidate,
) -> Result<Option<(Uuid, LearningUsage)>, AppError> {
    let map = details(tx, std::slice::from_ref(&target.source)).await?;
    Ok(map.get(&key(&target.source)).and_then(|d| usage(target, d)))
}

pub(super) async fn populate<'a>(
    tx: &mut Tx<'_>,
    questions: impl Iterator<Item = &'a QuestionRow>,
    views: &mut [LearningQuestion],
) -> Result<(), AppError> {
    let mut sources = Vec::new();
    let mut options = HashMap::new();
    let mut targets = HashMap::new();
    for (q, view) in questions.zip(views.iter()) {
        if view.meaning_choice.is_none() && view.multi_select.is_none() {
            continue;
        }
        let snapshot: AnswerSnapshot =
            serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
        if let Some(choice) = snapshot.choice {
            for o in &choice.options {
                let source = &choice.candidate_for(o)?.source;
                options.insert((q.id, o.option_id.clone()), key(source));
                sources.push(source.clone());
            }
            sources.push(choice.content.target.source.clone());
            if choice.strategy_version.as_deref()
                != Some(crate::question_bank::learning::SKILL_CHOICE)
            {
                targets.insert(q.id, choice.content.target);
            }
        }
        if let Some(multi) = snapshot.multi_select {
            for o in multi.options {
                options.insert((q.id, o.option_id), key(&o.source));
                sources.push(o.source);
            }
        }
    }
    let map = details(tx, &sources).await?;
    for view in views {
        let choices = if let Some(choice) = &mut view.meaning_choice {
            if let Some(target) = targets.get(&view.id) {
                choice.usage = map
                    .get(&key(&target.source))
                    .and_then(|detail| usage(target, detail))
                    .map(|(_, usage)| usage);
            }
            &mut choice.options
        } else if let Some(multi) = &mut view.multi_select {
            &mut multi.options
        } else {
            continue;
        };
        for option in choices {
            option.pos_label = options
                .get(&(view.id, option.option_id.clone()))
                .and_then(|k| map.get(k))
                .and_then(|d| d.label.clone());
        }
    }
    Ok(())
}
