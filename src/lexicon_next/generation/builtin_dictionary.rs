//! A bounded snapshot of the entry detector's evidence, shared by the model and the Admin tab.
use super::{
    super::detection::{NextDetectionInput, NextDetectionResult, detect},
    NextAgentSource,
};
use serde::Serialize;
use sqlx::PgPool;
use std::{collections::BTreeSet, mem};

const MAX_EXCERPT_CHARS: usize = 1400;

pub(super) async fn material(pool: &PgPool, headword: &str) -> NextAgentSource {
    let detected = detect(
        pool,
        NextDetectionInput {
            target_language: "en".into(),
            surface: headword.into(),
        },
        false,
    )
    .await;
    let (status, excerpt) = match detected {
        Ok(detection) if detection.matches.is_empty() => ("no_match", String::new()),
        Ok(detection) => match bounded_excerpt(detection) {
            Some(excerpt) => ("found", excerpt),
            None => ("unavailable", String::new()),
        },
        Err(error) => {
            tracing::warn!(code = ?error.code(), "built-in dictionary lookup failed for form generation");
            ("unavailable", String::new())
        }
    };
    NextAgentSource {
        source: "内置词典".into(),
        locator: String::new(),
        excerpt,
        status: status.into(),
    }
}

fn push_if_fits<T: Serialize>(items: &mut Vec<T>, item: T, remaining: &mut usize) -> bool {
    let size = serde_json::to_string(&item)
        .expect("dictionary evidence is serializable")
        .chars()
        .count()
        + usize::from(!items.is_empty());
    if size > *remaining {
        return false;
    }
    *remaining -= size;
    items.push(item);
    true
}

fn bounded_excerpt(mut detection: NextDetectionResult) -> Option<String> {
    let mut records = mem::take(&mut detection.matches);
    records.sort_by_key(|record| {
        (
            !record.term.eq_ignore_ascii_case(&detection.surface),
            record.phonetics.is_empty() || record.forms.is_empty(),
            record.phonetics.is_empty(),
            record.forms.is_empty(),
        )
    });

    // Keep the requested spelling and each part of speech visible before homonyms.
    let mut positions = BTreeSet::new();
    let mut term_positions = BTreeSet::new();
    let mut prioritized: Vec<_> = records
        .into_iter()
        .map(|record| {
            let first_term =
                term_positions.insert((record.term.to_lowercase(), record.part_of_speech.clone()));
            let rank = if positions.insert(record.part_of_speech.clone()) {
                0
            } else if first_term {
                1
            } else {
                2
            };
            (rank, record)
        })
        .collect();
    prioritized.sort_by_key(|(rank, _)| *rank);

    let mut remaining =
        MAX_EXCERPT_CHARS.saturating_sub(serde_json::to_string(&detection).ok()?.chars().count());
    let mut details = Vec::new();
    let mut other_records = Vec::new();
    for (rank, mut record) in prioritized {
        // Reserve room for pronunciation and form evidence in each selected record.
        let phonetics = record.phonetics.split_off(record.phonetics.len().min(2));
        let forms = record.forms.split_off(record.forms.len().min(1));
        let gloss = mem::take(&mut record.glosses)
            .into_iter()
            .next()
            .map(|gloss| gloss.chars().take(120).collect());
        if rank == 2 {
            record.glosses.extend(gloss);
            other_records.push(record);
        } else if push_if_fits(&mut detection.matches, record, &mut remaining) {
            details.push((phonetics, forms, gloss));
        }
    }

    let count = details.len();
    for (index, (phonetics, forms, gloss)) in details.into_iter().enumerate() {
        let budget = remaining / (count - index);
        let mut available = budget;
        let record = &mut detection.matches[index];
        for ipa in phonetics.into_iter().take(2) {
            push_if_fits(&mut record.phonetics, ipa, &mut available);
        }
        if let Some(gloss) = gloss {
            push_if_fits(&mut record.glosses, gloss, &mut available);
        }
        for form in forms.into_iter().take(11) {
            push_if_fits(&mut record.forms, form, &mut available);
        }
        remaining -= budget - available;
    }
    for record in other_records {
        push_if_fits(&mut detection.matches, record, &mut remaining);
    }

    (!detection.matches.is_empty())
        .then(|| serde_json::to_string(&detection).expect("dictionary evidence is serializable"))
}
