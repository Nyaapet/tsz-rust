//! Only the public C2 projection is shared. A candidate is derived from one
//! publication, independently of the other entries in the requested batch.
use super::*;
use crate::question_bank::{dto::QuestionCandidate, source};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

type Projection = Arc<Vec<QuestionCandidate>>;
type Entries = HashMap<Uuid, Projection>;

#[derive(Default)]
pub(crate) struct BoardFingerprints(Mutex<Generation>);

#[derive(Default)]
struct Generation {
    version: String,
    bytes: usize,
    // Existing questions may still refer to legacy publications.
    entries: HashMap<(Uuid, bool, bool), Projection>,
}

impl BoardFingerprints {
    pub(super) async fn resolve(
        &self,
        tx: &mut Tx<'_>,
        ids: &[Uuid],
        usage: LearningSourceUse,
        context: bool,
    ) -> Result<HashSet<String>, AppError> {
        let current = self.project(tx, ids, usage, context).await?;
        Ok(current
            .values()
            .flat_map(|rows| rows.iter().map(|c| c.content_fingerprint.clone()))
            .collect())
    }

    pub(crate) async fn validate_draws(
        &self,
        tx: &mut Tx<'_>,
        contents: &[&crate::question_bank::dto::BankQuestionContent],
        profile: &str,
    ) -> Result<(), AppError> {
        let mut ids = Vec::new();
        for content in contents {
            source::validate_content(content)?;
            if content.answer_profile != profile {
                return Err(crate::question_bank::source_changed());
            }
            ids.extend(content.options.iter().map(|o| o.candidate.source.entry_id));
        }
        ids.sort_unstable();
        ids.dedup();
        let current = self
            .project(tx, &ids, LearningSourceUse::NewQuestion, false)
            .await?;
        for option in contents.iter().flat_map(|c| &c.options) {
            if !current
                .get(&option.candidate.source.entry_id)
                .is_some_and(|rows| {
                    rows.iter()
                        .any(|c| c.answer_profile == profile && *c == option.candidate)
                })
            {
                return Err(crate::question_bank::source_changed());
            }
        }
        Ok(())
    }

    async fn project(
        &self,
        tx: &mut Tx<'_>,
        ids: &[Uuid],
        usage: LearningSourceUse,
        context: bool,
    ) -> Result<Entries, AppError> {
        use crate::learning_tasks::plans::preview_cache::catalogue_version;
        published::lock_learning_entries(tx, ids).await?;
        let version = catalogue_version(tx).await?;
        let key = |id| {
            (
                id,
                matches!(usage, LearningSourceUse::ExistingQuestion),
                context,
            )
        };
        let mut result = Entries::new();
        let mut missing = Vec::new();
        {
            let cache = self.0.lock().unwrap();
            for &id in ids {
                if cache.version == version
                    && let Some(rows) = cache.entries.get(&key(id))
                {
                    result.insert(id, rows.clone());
                } else {
                    missing.push(id);
                }
            }
        }
        if missing.is_empty() {
            return Ok(result);
        }
        let mut additions = Vec::new();
        for chunk in missing.chunks(64) {
            let documents = published::read_learning_snapshot(tx, chunk).await?;
            for &id in chunk {
                let Some(doc) = documents.get(&id).filter(|p| usage.accepts(p)) else {
                    continue;
                };
                let mut rows = Vec::new();
                for profile in ["BrE", "AmE"] {
                    let candidates = if context {
                        source::skill_documents(vec![doc], "C2", profile)?
                    } else {
                        source::project_documents(vec![doc], "C2", profile, &HashSet::new())?
                    };
                    rows.extend(candidates.regular);
                }
                let bytes = serde_json::to_vec(&rows).map_err(AppError::internal)?.len();
                let rows = Arc::new(rows);
                result.insert(id, rows.clone());
                additions.push((key(id), rows, bytes));
            }
        }
        if catalogue_version(tx).await? == version {
            const LIMIT: usize = 32 * 1024 * 1024;
            let mut cache = self.0.lock().unwrap();
            for (k, rows, bytes) in additions {
                if bytes > LIMIT {
                    continue;
                }
                if cache.version != version
                    || cache.bytes + bytes > LIMIT
                    || cache.entries.len() >= 16384
                {
                    *cache = Generation {
                        version: version.clone(),
                        ..Default::default()
                    };
                }
                if let std::collections::hash_map::Entry::Vacant(slot) = cache.entries.entry(k) {
                    slot.insert(rows);
                    cache.bytes += bytes;
                }
            }
        }
        Ok(result)
    }
}
