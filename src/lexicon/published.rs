//! Internal published-content boundary. Locks belong to the caller's transaction;
//! only new question generation needs to decode the current publication content.
use std::collections::HashMap;

use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use super::dto::{AdminWordV3, DraftFormsStepContentV3, DraftMeaningsStepContentV3};
use crate::error::AppError;

pub(crate) use super::service::form_senses::allowed_form_senses;

/// Native V3 content without the administrative envelope. Never an HTTP DTO.
pub struct PublishedContentV3 {
    pub excluded_form_ids: std::collections::HashSet<Uuid>,
    pub forms: DraftFormsStepContentV3,
    pub meanings: DraftMeaningsStepContentV3,
}

pub(crate) struct CurrentPublication {
    pub(crate) entry_id: Uuid,
    pub publication_id: Uuid,
    pub archive_generation: i64,
    pub(crate) snapshot: serde_json::Value,
    pub(crate) is_next: bool,
    pub(crate) teaching_eligible: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum LearningSourceUse {
    NewQuestion,
    ExistingQuestion,
}

impl LearningSourceUse {
    pub(crate) fn accepts(self, publication: &CurrentPublication) -> bool {
        publication.teaching_eligible
            && (publication.is_next || matches!(self, Self::ExistingQuestion))
    }
}

impl CurrentPublication {
    /// Availability checks intentionally do not call this: an existing run uses
    /// its own prompt/answer snapshots, not the latest publication's content.
    pub(crate) fn known_equivalents(&self) -> impl Iterator<Item = &str> {
        self.snapshot
            .get("known_equivalents")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
    }
    pub fn content_v3(&self) -> Result<PublishedContentV3, AppError> {
        self.question_content(None)
    }
    pub(crate) fn question_content(
        &self,
        profile: Option<&str>,
    ) -> Result<PublishedContentV3, AppError> {
        if self.is_next {
            let doc: crate::lexicon_next::assessment_document::StudentDocument =
                serde_json::from_value(self.snapshot.clone()).map_err(AppError::internal)?;
            if doc.id != self.entry_id {
                return Err(AppError::internal(std::io::Error::other(
                    "reviewed publication entry mismatch",
                )));
            }
            return Ok(doc.for_questions(profile));
        }
        let mut snapshot = self.snapshot.clone();
        crate::lexicon::voice_versions::project_stored_dubbing(&mut snapshot);
        let word: AdminWordV3 = serde_json::from_value(snapshot).map_err(AppError::internal)?;
        if word.id != self.entry_id {
            return Err(AppError::internal(std::io::Error::other(
                "publication entry mismatch",
            )));
        }
        Ok(PublishedContentV3 {
            excluded_form_ids: Default::default(),
            forms: word.forms,
            meanings: word.meanings,
        })
    }
}

/// Call after account/task/wordlist locks. Keep the sorted row locks until commit,
/// including unavailable entries, so publication and archive writers serialize.
pub(crate) async fn lock_entries_in(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<usize, AppError> {
    let rows: Vec<(Uuid, Option<Uuid>, Option<chrono::DateTime<chrono::Utc>>)> =
        sqlx::query_as("SELECT id,current_publication_id,archived_at FROM lexicon.entries WHERE id=ANY($1) ORDER BY id FOR SHARE")
            .bind(ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    Ok(rows.len())
}

/// Lock native rows in the same order as both source writers. A UNION view cannot take row locks.
pub(crate) async fn lock_learning_entries(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<usize, AppError> {
    let legacy = lock_entries_in(tx, ids).await?;
    let next = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM lexicon_next.entries WHERE id=ANY($1) ORDER BY id FOR SHARE",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(legacy + next.len())
}
/// Match the transaction-local gate of private_practice.current_publications.
/// Planning its private joins for every public point lookup is expensive.
pub(crate) async fn private_scope(tx: &mut Transaction<'_, Postgres>) -> Result<bool, AppError> {
    sqlx::query_scalar("SELECT nullif(current_setting('tsz.practice_run',true),'') IS NOT NULL")
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)
}

pub(crate) async fn read_learning_in(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, CurrentPublication>, AppError> {
    lock_learning_entries(tx, ids).await?;
    read_documents(tx, ids, ids.len() <= 64).await
}

/// For a read-only catalogue snapshot whose version is rechecked before use.
pub(crate) async fn read_learning_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, CurrentPublication>, AppError> {
    read_documents(tx, ids, false).await
}

/// Fingerprint misses are bounded batches of distinct entry IDs. Keep the
/// lookup correlated even when a cold batch contains many distractors.
pub(crate) async fn fingerprint_documents(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, CurrentPublication>, AppError> {
    read_documents(tx, ids, true).await
}

async fn read_documents(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
    point_lookup: bool,
) -> Result<HashMap<Uuid, CurrentPublication>, AppError> {
    let query = if point_lookup && !private_scope(tx).await? {
        "SELECT p.entry_id,p.publication_id,p.wordlist_archive_generation,p.snapshot,p.is_next,p.teaching_eligible
         FROM unnest($1::uuid[]) AS i(id)
         CROSS JOIN LATERAL (
             SELECT * FROM learning_source.current_publications WHERE entry_id=i.id OFFSET 0
         ) p"
    } else {
        "SELECT entry_id,publication_id,wordlist_archive_generation,snapshot,is_next,teaching_eligible FROM private_practice.current_publications WHERE entry_id=ANY($1)"
    };
    let rows: Vec<(Uuid, Uuid, i64, serde_json::Value, bool, bool)> = sqlx::query_as(query)
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(rows
        .into_iter()
        .map(
            |(
                entry_id,
                publication_id,
                archive_generation,
                snapshot,
                is_next,
                teaching_eligible,
            )| {
                (
                    entry_id,
                    CurrentPublication {
                        entry_id,
                        publication_id,
                        archive_generation,
                        snapshot,
                        is_next,
                        teaching_eligible,
                    },
                )
            },
        )
        .collect())
}
