mod publication;
mod worker;

// Review approvals are shortlist entries. Selection still proves each contrast.
const VERSION: &str = "context-review-v8";
const MAX_ATTEMPTS: i16 = 3;

pub use publication::prepare_once;
pub(crate) use publication::schedule;
pub use worker::run_once;
pub(crate) use worker::run_worker;

use super::*;
use crate::question_bank::dto::QuestionCandidate;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use std::collections::HashSet;

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Positive {
    pub source: QuestionSource,
    pub definition: String,
    pub visible: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Context {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    wordlist: bool,
    version: String,
    pub entry_id: Uuid,
    pub publication_id: Uuid,
    pub archive_generation: i64,
    pub evidence_revision: Vec<u8>,
    structure_id: Uuid,
    pub word: String,
    pub prompt: String,
    pub part_of_speech: String,
    pub profile: String,
    pub level: String,
    pub positives: Vec<Positive>,
    pub other_meanings: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Outcome {
    pub paused: bool,
    pub approved: Vec<Approval>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approval {
    pub source: QuestionSource,
    pub fingerprint: String,
}

pub(super) struct Preparation {
    pub context: Context,
    pub refresh: Option<(Outcome, Outcome)>,
    pub units: Vec<String>,
}

fn within(value: &str, max: usize) -> bool {
    let count = value.chars().count();
    count > 0 && count <= max
}

impl Context {
    pub(super) fn for_frame(
        material: &Material<'_>,
        structure_id: Uuid,
        word: &str,
        prompt: &str,
        level: &str,
        positive: &[QuestionCandidate],
        evidence_revision: &[u8],
    ) -> Option<Self> {
        if !(2..=8).contains(&positive.len()) || !within(word, 255) || !within(prompt, 500) {
            return None;
        }
        let visible: HashSet<_> = visible_correct_options(positive)
            .iter()
            .map(|row| &row.source)
            .collect();
        let all: HashSet<_> = positive.iter().map(|row| &row.source).collect();
        let mut other_meanings = BTreeSet::new();
        for sense in &material.meanings.senses {
            for d in definitions(sense, level) {
                let Some((id, text)) = definition_text(d) else {
                    continue;
                };
                if !all.iter().any(|s| s.definition_id == id) {
                    other_meanings.insert(text.to_owned());
                }
            }
        }
        if other_meanings.len() > 32
            || !other_meanings.iter().all(|term| within(term, 1000))
            || !positive.iter().all(|row| within(&row.definition, 1000))
        {
            return None;
        }
        let mut positives: Vec<_> = positive
            .iter()
            .map(|row| Positive {
                source: row.source.clone(),
                definition: row.definition.clone(),
                visible: visible.contains(&row.source),
            })
            .collect();
        positives.sort_unstable_by_key(|row| {
            (
                row.source.sense_id,
                row.source.definition_id,
                row.source.form_id,
            )
        });
        Some(Self {
            wordlist: false,
            version: VERSION.into(),
            entry_id: material.entry,
            publication_id: material.publication,
            archive_generation: material.archive_generation,
            evidence_revision: evidence_revision.to_vec(),
            structure_id,
            word: word.to_owned(),
            prompt: prompt.to_owned(),
            part_of_speech: material.pos.pos.clone(),
            profile: positive[0].answer_profile.clone(),
            level: level.to_owned(),
            positives,
            other_meanings: other_meanings.into_iter().collect(),
        })
    }

    pub(super) fn key(&self) -> Result<Vec<u8>, AppError> {
        crate::platform::hash_json(self)
    }
}

#[derive(Serialize, sqlx::FromRow)]
struct DictionaryRevision {
    id: i64,
    version: String,
    input_sha256: Option<String>,
    source_version: Option<String>,
    parser_version: Option<String>,
}

pub(super) async fn evidence_revision(
    tx: &mut Tx<'_>,
    formal: Option<&str>,
) -> Result<Vec<u8>, AppError> {
    let catalog: Option<DictionaryRevision> = sqlx::query_as(
        "SELECT d.id,d.version,c.input_sha256,c.source_version,c.parser_version FROM dictionary.datasets d
         LEFT JOIN dictionary.content_imports c ON d.id=c.dataset_id WHERE d.status='active'",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    crate::platform::hash_json(&(catalog, formal))
}

pub(super) async fn cached(
    tx: &mut Tx<'_>,
    publications: &[Uuid],
    profile: &str,
    level: &str,
    evidence_revision: &[u8],
) -> Result<HashMap<Vec<u8>, (Outcome, bool)>, AppError> {
    if publications.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, (Vec<u8>, Option<Json<Outcome>>, bool)>(
        "SELECT cache_key, result, pending AND (
            attempts < $5
            OR coalesce(leased_until > clock_timestamp(), false)
         ) FROM learning_source.multiselect_review_jobs
         WHERE publication_id=ANY($1) AND context->>'profile'=$2 AND context->>'level'=$3
           AND context->>'version'=$4 AND context->'evidence_revision'=$6",
    )
    .bind(publications)
    .bind(profile)
    .bind(level)
    .bind(VERSION)
    .bind(MAX_ATTEMPTS)
    .bind(Json(evidence_revision))
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(rows
        .into_iter()
        .map(|(key, result, preparing)| (key, (result.map(|r| r.0).unwrap_or_default(), preparing)))
        .collect())
}

pub(super) async fn enqueue(
    tx: &mut Tx<'_>,
    key: &[u8],
    preparation: &Preparation,
) -> Result<bool, AppError> {
    let context = &preparation.context;
    let refresh = preparation.refresh.as_ref();
    // A preview may recover an exhausted job once after cooldown. The worker
    // never requeues it on its own. Compare completed results before refreshing.
    let affected = sqlx::query(
        "INSERT INTO learning_source.multiselect_review_jobs(cache_key,publication_id,context)
         VALUES($1,$2,$3)
         ON CONFLICT(cache_key) DO UPDATE
         SET pending=true, attempts=0, available_at=clock_timestamp(), lease_token=NULL, leased_until=NULL,
             recovered_after_cooldown=multiselect_review_jobs.recovered_after_cooldown
                 OR multiselect_review_jobs.pending,
             result=CASE WHEN multiselect_review_jobs.pending THEN multiselect_review_jobs.result ELSE $5 END
         WHERE (NOT multiselect_review_jobs.pending AND multiselect_review_jobs.result=$4)
            OR (multiselect_review_jobs.pending AND multiselect_review_jobs.attempts=$6
                AND NOT multiselect_review_jobs.recovered_after_cooldown
                AND multiselect_review_jobs.available_at<=statement_timestamp()
                AND (multiselect_review_jobs.leased_until IS NULL
                    OR multiselect_review_jobs.leased_until<=statement_timestamp()))",
    )
    .bind(key)
    .bind(context.publication_id)
    .bind(Json(context))
    .bind(refresh.map(|(prior, _)| Json(prior)))
    .bind(refresh.map(|(_, next)| Json(next)))
    .bind(MAX_ATTEMPTS)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if affected.rows_affected() != 0 {
        return Ok(true);
    }

    // Another preview may have queued this frame since the catalogue read its cache.
    sqlx::query_scalar(
        "SELECT pending AND (attempts<$2 OR coalesce(leased_until>clock_timestamp(),false))
         FROM learning_source.multiselect_review_jobs WHERE cache_key=$1",
    )
    .bind(key)
    .bind(MAX_ATTEMPTS)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)
}

/// Cache only vetted reference suggestions for an exact published target.
/// The requesting learner, list, answers and notes are deliberately absent.
pub(crate) async fn wordlist_suggestions(
    tx: &mut Tx<'_>,
    rows: &[QuestionCandidate],
    level: &str,
    prepare: bool,
    queue: &mut WordlistQueue,
) -> Result<(HashMap<QuestionSource, String>, bool), AppError> {
    let Some(first) = rows.first() else {
        return Ok(Default::default());
    };
    if rows.len() > 3
        || rows
            .iter()
            .any(|r| !within(&r.definition, 1000) || r.part_of_speech != first.part_of_speech)
        || !within(&first.spelling, 255)
    {
        return Ok(Default::default());
    }
    let generation:Option<i64>=sqlx::query_scalar("SELECT wordlist_archive_generation FROM learning_source.next_entries WHERE id=$1 AND current_publication_id=$2 AND teaching_eligible AND nullif(current_setting('tsz.practice_run',true),'') IS NULL")
        .bind(first.source.entry_id).bind(first.source.publication_id).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    let Some(archive_generation) = generation else {
        return Ok(Default::default());
    };
    let others: BTreeSet<_> = first
        .other_definitions
        .iter()
        .filter(|d| !rows.iter().any(|r| r.definition == **d))
        .cloned()
        .collect();
    if others.len() > 32 || others.iter().any(|s| !within(s, 1000)) {
        return Ok(Default::default());
    }
    let contrast = super::contrast::Contrast::open(tx).await?;
    let mut positives: Vec<_> = rows
        .iter()
        .map(|r| Positive {
            source: r.source.clone(),
            definition: r.definition.clone(),
            visible: true,
        })
        .collect();
    positives.sort_by_key(|r| r.source.definition_id);
    let context = Context {
        wordlist: true,
        version: VERSION.to_owned(),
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
    };
    let key = context.key()?;
    let saved = sqlx::query_as::<_, (Option<Json<Outcome>>, bool, bool, bool)>(
        "SELECT result, pending,
                attempts<$2 OR coalesce(leased_until>clock_timestamp(),false),
                NOT recovered_after_cooldown AND available_at<=statement_timestamp()
         FROM learning_source.multiselect_review_jobs WHERE cache_key=$1",
    )
    .bind(&key)
    .bind(MAX_ATTEMPTS)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    match saved {
        Some((Some(Json(result)), false, _, _)) if !result.paused => {
            return Ok((
                result
                    .approved
                    .into_iter()
                    .map(|r| (r.source, r.fingerprint))
                    .collect(),
                false,
            ));
        }
        Some((_, false, _, _)) | Some((_, true, false, false)) => return Ok(Default::default()),
        Some((_, true, true, _)) => return Ok((HashMap::new(), true)),
        _ => {}
    }
    if prepare && (queue.0.len() < 8 || queue.0.contains_key(&key)) {
        queue.0.entry(key).or_insert(Preparation {
            context,
            units: vec![],
            refresh: None,
        });
        return Ok((HashMap::new(), true));
    }
    Ok(Default::default())
}

/// Preview order belongs to the learner. Queue locks must have a shared order.
#[derive(Default)]
pub(crate) struct WordlistQueue(BTreeMap<Vec<u8>, Preparation>);
impl WordlistQueue {
    pub(crate) async fn flush(self, tx: &mut Tx<'_>) -> Result<(), AppError> {
        for (key, prep) in self.0 {
            enqueue(tx, &key, &prep).await?;
        }
        Ok(())
    }
}
