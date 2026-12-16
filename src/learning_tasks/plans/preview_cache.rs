//! One-minute, process-local reuse of a checked, ordinary wordlist choice preview.
//! The client supplies only the existing fingerprint. The cached answers never leave the server.
use super::dto::{LearningPlanPreview, PreviewLearningPlan};
use crate::{
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{
        dto::LearningTaskType,
        mastery,
        question::{Candidate, business_window},
        repository::{Tx, learner, now, sources},
    },
};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    user: Uuid,
    configuration: Vec<u8>,
    list_revision: i64,
    level: String,
    accent: String,
    catalogue: String,
}

type Prepared = (LearningPlanPreview, Vec<Candidate>);

#[derive(Default)]
pub(crate) struct PreviewCache(Mutex<VecDeque<(Stamp, Instant, Prepared)>>);

impl PreviewCache {
    pub(super) fn store(
        &self,
        stamp: Stamp,
        preview: &LearningPlanPreview,
        candidates: Vec<Candidate>,
    ) {
        // Bound memory by count and by size of each eligible list.
        if !preview.can_create || preview.entry_count > 50 || candidates.len() > 100 {
            return;
        }
        let mut entries = self.0.lock().expect("choice preview cache");
        entries.retain(|(key, expires, _)| *key != stamp && *expires > Instant::now());
        if entries.len() >= 32 {
            entries.pop_front();
        }
        entries.push_back((
            stamp,
            Instant::now() + Duration::from_secs(60),
            (preview.clone(), candidates),
        ));
    }

    pub(super) async fn reuse(
        &self,
        tx: &mut Tx<'_>,
        auth: &AuthUser,
        input: &PreviewLearningPlan,
        fingerprint: &str,
    ) -> Result<Option<Prepared>, AppError> {
        let Some(stamp) = stamp(tx, auth, input).await? else {
            return Ok(None);
        };
        let hit = self
            .0
            .lock()
            .expect("choice preview cache")
            .iter()
            .find(|(key, expires, (preview, _))| {
                *key == stamp
                    && *expires > Instant::now()
                    && preview.preview_fingerprint == fingerprint
            })
            .map(|(_, _, prepared)| prepared.clone());
        let Some((mut preview, candidates)) = hit else {
            return Ok(None);
        };

        // Keep the original permission and source locks. A concurrent catalogue
        // write while taking them turns the hit into an ordinary recomputation.
        let access = sources(tx, auth, &input.wordlist_ids).await?;
        if access.lists.len() != 1 || access.practice_run.is_some() {
            return Ok(None);
        }
        lock_choice_dependencies(tx, &candidates).await?;
        if !unchanged(tx, &stamp).await? {
            return Ok(None);
        }
        preview.server_time = now(tx).await?;
        preview.business_day = business_window(preview.server_time).0;
        Ok(Some((preview, candidates)))
    }
}

// Keep the evidence for the selected options stable until the create commits,
// but do not load full evidence or search the catalogue again.
async fn lock_choice_dependencies(
    tx: &mut Tx<'_>,
    candidates: &[Candidate],
) -> Result<(), AppError> {
    let mut entries = BTreeSet::new();
    let mut terms = BTreeSet::new();
    for choice in candidates.iter().filter_map(|c| c.answer.choice.as_ref()) {
        for candidate in std::iter::once(&choice.content.target)
            .chain(choice.content.options.iter().map(|o| &o.candidate))
        {
            entries.insert(candidate.source.entry_id);
            terms.extend(
                candidate
                    .accepted_spellings
                    .iter()
                    .map(|s| crate::platform::text::key_v1(s)),
            );
        }
    }
    sqlx::query("SELECT id FROM dictionary.datasets WHERE status='active' ORDER BY id FOR SHARE")
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    crate::lexicon::published::lock_learning_entries(tx, &entries.into_iter().collect::<Vec<_>>())
        .await?;
    sqlx::query(
        "SELECT c.source_key FROM dictionary.entry_contents c
         JOIN dictionary.datasets d ON d.id=c.dataset_id
         WHERE d.status='active' AND c.normalized_term=ANY($1)
         ORDER BY c.source_key FOR SHARE OF c",
    )
    .bind(terms.into_iter().collect::<Vec<_>>())
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

pub(super) async fn stamp(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    input: &PreviewLearningPlan,
) -> Result<Option<Stamp>, AppError> {
    use crate::question_bank::learning::{CHOICE_EN_TO_ZH, STRICT_POLICY};
    if input.task_type != LearningTaskType::Longterm
        || input.wordlist_ids.len() != 1
        || input.question_type.as_deref() != Some(CHOICE_EN_TO_ZH)
        || input.choice_policy.as_deref() != Some(STRICT_POLICY)
        || input.practice_mode.as_deref() != Some(mastery::MODE)
        || input.schedule.is_some()
        || input.follow_along_mode.is_some()
        || input.translation_mode.is_some()
    {
        return Ok(None);
    }
    // Private practice grants and explicitly selected meanings can run a
    // different, potentially stateful question selection path.
    let revision: Option<i64> = sqlx::query_scalar(
        "SELECT revision FROM wordlists w WHERE id=$1 AND owner_user_id=$2 AND deleted_at IS NULL
         AND NOT EXISTS (SELECT FROM private_practice.grants g WHERE g.wordlist_id=w.id)
         AND NOT EXISTS (SELECT FROM wordlist_items i WHERE i.wordlist_id=w.id AND i.meaning_selection IS NOT NULL)
         FOR SHARE OF w",
    ).bind(input.wordlist_ids[0]).bind(auth.subject).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    let Some(list_revision) = revision else {
        return Ok(None);
    };
    let settings = learner(tx, auth).await?;
    Ok(Some(Stamp {
        user: auth.subject,
        configuration: crate::platform::hash_json(input)?,
        list_revision,
        level: settings.cefr_level,
        accent: settings.english_variant,
        catalogue: catalogue_version(tx).await?,
    }))
}

pub(super) async fn unchanged(tx: &mut Tx<'_>, stamp: &Stamp) -> Result<bool, AppError> {
    Ok(catalogue_version(tx).await? == stamp.catalogue)
}

async fn catalogue_version(tx: &mut Tx<'_>) -> Result<String, AppError> {
    sqlx::query_scalar("SELECT COALESCE(sum(revision), 0)::text FROM learning_source.choice_preview_catalogue_version")
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)
}
