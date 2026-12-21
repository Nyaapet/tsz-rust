//! One-minute, process-local reuse of a checked, ordinary wordlist choice preview.
//! The client supplies only the existing fingerprint. The cached answers never leave the server.
use super::dto::{LearningPlanPreview, PreviewLearningPlan};
use crate::question_bank::learning::{ChoiceSnapshot, PreparedChoice, STRATEGY_VERSION};
use crate::{
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{
        dto::LearningContext,
        mastery,
        question::{Candidate, business_window},
        repository::{SourceAccess, Tx, learner, now, sources},
    },
};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    user: Uuid,
    configuration: Vec<u8>,
    list_revision: i64,
    generation: Option<i64>,
    level: String,
    accent: String,
    catalogue: String,
}

type Prepared = (LearningPlanPreview, Vec<Candidate>);

struct Entry {
    stamp: Stamp,
    expires: Instant,
    prepared: Arc<Prepared>,
    bytes: usize,
    summary_bytes: usize,
    cycles: VecDeque<Uuid>,
}

#[derive(Default)]
pub(crate) struct PreviewCache {
    pub(in crate::learning_tasks) fingerprints: Arc<super::BoardFingerprints>,
    entries: Mutex<VecDeque<Entry>>,
    catalogues: Mutex<HashMap<PublicKey, Arc<crate::question_bank::learning::Draws>>>,
    batches: Mutex<HashMap<Vec<u8>, Weak<tokio::sync::OnceCell<super::CandidatePool>>>>,
    pending: Mutex<HashMap<Vec<u8>, Weak<tokio::sync::Mutex<()>>>>,
}

mod material;
#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) struct PublicKey {
    catalogue: String,
    level: String,
    accent: String,
    meaning: bool,
}

impl PreviewCache {
    // Overlap only. No learner metadata, grants, custom text, selections or
    // personal state can enter the shared computation.
    pub(super) fn batch(
        &self,
        stamp: &Stamp,
        input: &PreviewLearningPlan,
        access: &SourceAccess,
    ) -> Result<Arc<tokio::sync::OnceCell<super::CandidatePool>>, AppError> {
        if !access.custom.is_empty() {
            return Ok(Arc::default());
        }
        let ids: Vec<_> = access.ordered.iter().map(|(_, entry)| entry).collect();
        let key = crate::platform::hash_json(&(
            &stamp.catalogue,
            &stamp.level,
            &stamp.accent,
            &input.question_type,
            ids,
        ))?;
        let mut batches = self.batches.lock().expect("public choice preparation");
        batches.retain(|_, v| v.strong_count() > 0);
        if let Some(cell) = batches.get(&key).and_then(Weak::upgrade) {
            return Ok(cell);
        }
        let cell = Arc::new(tokio::sync::OnceCell::new());
        batches.insert(key, Arc::downgrade(&cell));
        Ok(cell)
    }

    pub(super) async fn draws(
        &self,
        tx: &mut Tx<'_>,
        stamp: &Stamp,
        input: &PreviewLearningPlan,
    ) -> Result<Arc<crate::question_bank::learning::Draws>, AppError> {
        // Establish the repeatable-read snapshot before publishing any shared
        // results. A catalogue write during generation advances the next key.
        if !unchanged(tx, stamp).await? {
            return Err(super::conflict("题库已变化，请重新预览"));
        }
        Ok(self.catalogue(PublicKey::new(stamp, input)))
    }

    fn catalogue(&self, key: PublicKey) -> Arc<crate::question_bank::learning::Draws> {
        let mut catalogues = self.catalogues.lock().expect("choice catalogues");
        if let Some(draws) = catalogues.get(&key) {
            return draws.clone();
        }
        catalogues.retain(|k, _| k.catalogue == key.catalogue);
        if catalogues.len() >= 4 {
            catalogues.clear();
        }
        catalogues.entry(key).or_default().clone()
    }

    // Never wait for another preparer with a pool connection or row lock.
    pub(super) fn flight(
        &self,
        auth: &AuthUser,
        input: &PreviewLearningPlan,
    ) -> Result<Arc<tokio::sync::Mutex<()>>, AppError> {
        let key = crate::platform::hash_json(&(auth.subject, input))?;
        let mut pending = self.pending.lock().expect("choice preview flights");
        pending.retain(|_, v| v.strong_count() > 0);
        if let Some(lock) = pending.get(&key).and_then(Weak::upgrade) {
            return Ok(lock);
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        pending.insert(key, Arc::downgrade(&lock));
        Ok(lock)
    }

    pub(super) fn store(
        &self,
        stamp: Stamp,
        preview: &LearningPlanPreview,
        candidates: Vec<Candidate>,
        cycle: Option<Uuid>,
    ) {
        const BUDGET: usize = 64 * 1024 * 1024;
        if !preview.can_create {
            return;
        }
        // Budget the summary independently. Oversized evidence is recomputed
        // on creation and never forces a repeated read to search again.
        let Ok(summary_bytes) = serde_json::to_vec(preview).map(|v| v.len()) else {
            return;
        };
        if summary_bytes > BUDGET / 2 {
            return;
        }
        let weight = serde_json::to_vec(&candidates).map(|v| v.len() + summary_bytes);
        let (bytes, candidates) = match weight {
            Ok(bytes) if bytes <= BUDGET / 2 => (bytes, candidates),
            _ => (summary_bytes, Vec::new()),
        };
        let mut retired = Vec::new();
        let mut entries = self.entries.lock().expect("choice preview cache");
        entries.retain(|entry| entry.expires > Instant::now());
        let mut cycles = entries
            .iter()
            .position(|e| e.stamp == stamp)
            .and_then(|i| entries.remove(i))
            .filter(|e| e.prepared.0.preview_fingerprint == preview.preview_fingerprint)
            .map(|e| e.cycles)
            .unwrap_or_default();
        if candidates.is_empty() {
            cycles.clear();
        } else if let Some(id) = cycle {
            cycles.push_front(id);
            cycles.truncate(100);
        }
        // Evict heavy draws first. A later create can prepare them from
        // the public index, while the small confirmed preview stays useful.
        let mut weight = entries.iter().map(|e| e.bytes).sum::<usize>() + bytes;
        for entry in entries.iter_mut() {
            if weight <= BUDGET {
                break;
            }
            if let Some(data) = Arc::get_mut(&mut entry.prepared)
                && !data.1.is_empty()
            {
                retired.push(std::mem::take(&mut data.1));
                weight -= entry.bytes - entry.summary_bytes;
                entry.bytes = entry.summary_bytes;
                entry.cycles.clear();
            }
        }
        while entries.len() >= 128 || weight > BUDGET {
            let Some(old) = entries.pop_front() else {
                break;
            };
            weight -= old.bytes;
        }
        entries.push_back(Entry {
            stamp,
            expires: Instant::now() + Duration::from_secs(60),
            prepared: Arc::new((preview.clone(), candidates)),
            bytes,
            summary_bytes,
            cycles,
        });
    }

    pub(super) async fn reuse(
        &self,
        tx: &mut Tx<'_>,
        auth: &AuthUser,
        input: &PreviewLearningPlan,
        fingerprint: Option<&str>,
        stamp: &Stamp,
    ) -> Result<Option<Prepared>, AppError> {
        let hit = self
            .entries
            .lock()
            .expect("choice preview cache")
            .iter()
            .find(|entry| {
                &entry.stamp == stamp
                    && entry.expires > Instant::now()
                    && fingerprint.is_none_or(|value| {
                        !entry.prepared.1.is_empty()
                            && entry.prepared.0.preview_fingerprint == value
                    })
            })
            .map(|entry| entry.prepared.clone());
        let Some(hit) = hit else {
            return Ok(None);
        };

        let mut preview = hit.0.clone();
        let candidates = &hit.1;
        // Keep the original permission and source locks. A concurrent catalogue
        // write while taking them turns the hit into an ordinary recomputation.
        if fingerprint.is_some() {
            let access = sources(tx, auth, &input.wordlist_ids).await?;
            if access.lists.get(&input.wordlist_ids[0])
                != Some(&(stamp.list_revision, stamp.generation))
                || access.practice_run.is_some()
            {
                return Ok(None);
            }
            lock_choice_dependencies(tx, candidates).await?;
        } else if crate::private_practice::authorize(tx, auth.subject, &input.wordlist_ids)
            .await?
            .is_some()
        {
            return Ok(None);
        }
        if !unchanged(tx, stamp).await? {
            return Ok(None);
        }
        preview.server_time = now(tx).await?;
        if preview.business_day != business_window(preview.server_time).0 {
            return Ok(None);
        }
        let candidates = if fingerprint.is_some() {
            candidates.clone()
        } else {
            Vec::new()
        };
        Ok(Some((preview, candidates)))
    }

    // A committed cycle, not a client-provided list ID, identifies the draw.
    // The run transaction already holds the account, task, list and target locks.
    pub(super) async fn first_batch(
        &self,
        tx: &mut Tx<'_>,
        user: Uuid,
        cycle: Uuid,
        settings: &LearningContext,
        access: &SourceAccess,
        selected: &[&super::QuestionRow],
    ) -> Result<Vec<PreparedChoice>, AppError> {
        if access.practice_run.is_some() || access.lists.len() != 1 {
            return Ok(Vec::new());
        }
        let hit = self
            .entries
            .lock()
            .expect("choice preview cache")
            .iter()
            .find(|entry| {
                entry.cycles.contains(&cycle)
                    && entry.stamp.user == user
                    && entry.expires > Instant::now()
                    && entry.stamp.level == settings.cefr_level
                    && entry.stamp.accent == settings.english_variant
                    && entry.prepared.1.iter().all(|c| {
                        access.lists.get(&c.source_wordlist_id)
                            == Some(&(entry.stamp.list_revision, entry.stamp.generation))
                    })
            })
            .map(|entry| (entry.stamp.clone(), entry.prepared.clone()));
        let Some((stamp, snapshot)) = hit else {
            return self
                .public_batch(tx, user, cycle, settings, access, selected)
                .await;
        };
        let memberships: BTreeSet<_> = selected
            .iter()
            .map(|unit| unit.source_membership_id)
            .collect();
        let candidates: Vec<_> = snapshot
            .1
            .iter()
            .filter(|c| memberships.contains(&c.source_membership_id))
            .filter_map(|c| {
                Some(PreparedChoice {
                    membership: c.source_membership_id,
                    draw: Arc::new(c.answer.choice.clone()?),
                })
            })
            .collect();
        lock_draws(tx, candidates.iter().map(|c| c.draw.as_ref()).collect()).await?;
        if !unchanged(tx, &stamp).await? {
            return Ok(Vec::new());
        }
        Ok(candidates)
    }

    // The short-lived personal cache may have evicted this cycle. A public
    // draw is keyed by catalogue, level, dialect, direction and exact target.
    // Rebind it only to a pristine strict cycle with ordinary list semantics.
    async fn public_batch(
        &self,
        tx: &mut Tx<'_>,
        user: Uuid,
        cycle: Uuid,
        settings: &LearningContext,
        access: &SourceAccess,
        selected: &[&super::QuestionRow],
    ) -> Result<Vec<PreparedChoice>, AppError> {
        if selected.is_empty() || !access.custom.is_empty() {
            return Ok(Vec::new());
        }
        let list = selected[0].source_wordlist_id;
        let direction:Option<bool>=sqlx::query_scalar(
            "SELECT t.question_type='choice_en_to_zh'
             FROM learning_initial_choice_batches b
             JOIN learning_cycles c ON c.id=b.cycle_id
             JOIN learning_tasks t ON t.id=c.task_id
             JOIN wordlists w ON t.wordlist_ids=ARRAY[w.id]
             WHERE b.cycle_id=$1 AND t.user_id=$2 AND w.id=$3
               AND (w.owner_user_id=$2 OR (w.owner_user_id IS NULL AND w.state='published'))
               AND w.deleted_at IS NULL
               AND NOT EXISTS(SELECT FROM private_practice.grants g WHERE g.wordlist_id=w.id)
               AND NOT EXISTS(SELECT FROM wordlist_items i WHERE i.wordlist_id=w.id AND i.meaning_selection IS NOT NULL)
               AND NOT EXISTS(SELECT FROM learning_cycle_units u WHERE u.cycle_id=b.cycle_id AND u.source_revision<>w.revision)"
        ).bind(cycle).bind(user).bind(list).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
        let Some(meaning) = direction else {
            return Ok(Vec::new());
        };
        let key = PublicKey {
            catalogue: catalogue_version(tx).await?,
            level: settings.cefr_level.clone(),
            accent: settings.english_variant.clone(),
            meaning,
        };
        let draws = self.catalogue(key.clone());
        let mut targets = Vec::with_capacity(selected.len());
        for unit in selected {
            let Some(value) = unit.answer_snapshot.get("choice").filter(|v| v.is_object()) else {
                return Ok(Vec::new());
            };
            let choice: ChoiceSnapshot =
                serde::Deserialize::deserialize(value).map_err(AppError::internal)?;
            if !choice.deferred
                || choice.strategy_version.as_deref() != Some(STRATEGY_VERSION)
                || unit.source_wordlist_id != list
            {
                return Ok(Vec::new());
            }
            targets.push(choice.content.target);
        }
        key.recover(tx, &targets, &draws).await?;
        let mut batch = Vec::with_capacity(selected.len());
        for (unit, target) in selected.iter().zip(&targets) {
            let Some(draw) = draws.prepared(target) else {
                return Ok(Vec::new());
            };
            batch.push(PreparedChoice {
                membership: unit.source_membership_id,
                draw,
            });
        }
        lock_draws(tx, batch.iter().map(|item| item.draw.as_ref()).collect()).await?;
        if catalogue_version(tx).await? != key.catalogue {
            return Ok(Vec::new());
        }
        Ok(batch)
    }
}

// Keep the evidence for the selected options stable until the create commits,
// but do not load full evidence or search the catalogue again.
pub(super) async fn lock_choice_dependencies(
    tx: &mut Tx<'_>,
    candidates: &[Candidate],
) -> Result<(), AppError> {
    lock_draws(
        tx,
        candidates
            .iter()
            .filter_map(|c| c.answer.choice.as_ref())
            .collect(),
    )
    .await
}

async fn lock_draws(tx: &mut Tx<'_>, draws: Vec<&ChoiceSnapshot>) -> Result<(), AppError> {
    let mut entries = BTreeSet::new();
    let mut terms = BTreeSet::new();
    for choice in draws {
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

pub(super) fn eligible(input: &PreviewLearningPlan) -> bool {
    use crate::question_bank::learning::{CHOICE, CHOICE_EN_TO_ZH, STRICT_POLICY};
    input.wordlist_ids.len() == 1
        && matches!(
            input.question_type.as_deref(),
            Some(CHOICE_EN_TO_ZH | CHOICE)
        )
        && input.choice_policy.as_deref() == Some(STRICT_POLICY)
        && input.practice_mode.as_deref() == Some(mastery::MODE)
        && input.follow_along_mode.is_none()
        && input.translation_mode.is_none()
        && input.skill_config.is_none()
}

pub(super) async fn stamp(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    input: &PreviewLearningPlan,
) -> Result<Option<Stamp>, AppError> {
    if !eligible(input) {
        return Ok(None);
    }
    // Private practice grants and explicitly selected meanings can run a
    // different, potentially stateful question selection path.
    let revision: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT revision, CASE WHEN owner_user_id IS DISTINCT FROM $2 THEN learning_public_generation END
         FROM wordlists w WHERE id=$1 AND (owner_user_id=$2 OR (owner_user_id IS NULL AND state='published')) AND deleted_at IS NULL
         AND NOT EXISTS (SELECT FROM private_practice.grants g WHERE g.wordlist_id=w.id)
         AND NOT EXISTS (SELECT FROM wordlist_items i WHERE i.wordlist_id=w.id AND i.meaning_selection IS NOT NULL)
         FOR SHARE OF w",
    ).bind(input.wordlist_ids[0]).bind(auth.subject).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    let Some((list_revision, generation)) = revision else {
        return Ok(None);
    };
    let settings = learner(tx, auth).await?;
    Ok(Some(Stamp {
        user: auth.subject,
        configuration: crate::platform::hash_json(input)?,
        list_revision,
        generation,
        level: settings.cefr_level,
        accent: settings.english_variant,
        catalogue: catalogue_version(tx).await?,
    }))
}

pub(super) async fn unchanged(tx: &mut Tx<'_>, stamp: &Stamp) -> Result<bool, AppError> {
    Ok(catalogue_version(tx).await? == stamp.catalogue)
}

pub(in crate::learning_tasks) async fn catalogue_version(
    tx: &mut Tx<'_>,
) -> Result<String, AppError> {
    sqlx::query_scalar("SELECT COALESCE(sum(revision), 0)::text FROM learning_source.choice_preview_catalogue_version")
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)
}
