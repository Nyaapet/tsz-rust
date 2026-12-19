//! Only share work with requests that began before this batch. A later
//! request may follow a committed write and needs a fresh read.
use super::*;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) struct BatchKey {
    pub student: Uuid,
    pub security_version: i64,
    pub day: chrono::NaiveDate,
    pub history: bool,
    pub lists: Vec<Uuid>,
    pub tasks: Vec<Uuid>,
}

type Plans = Vec<Arc<LearningPlan>>;
struct Reading {
    started: Instant,
    sender: broadcast::Sender<Plans>,
}

#[derive(Default)]
pub(crate) struct BoardReads {
    active: Mutex<HashMap<BatchKey, Reading>>,
    pub(super) fingerprints: Arc<BoardFingerprints>,
}

struct Leader<'a> {
    reads: &'a BoardReads,
    key: &'a BatchKey,
    result: Option<Plans>,
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        // Closing the channel also releases followers after cancellation or failure.
        let reading = self.reads.active.lock().unwrap().remove(self.key);
        if let (Some(reading), Some(plans)) = (reading, self.result.take()) {
            let _ = reading.sender.send(plans);
        }
    }
}

impl BoardReads {
    pub(super) async fn load(
        &self,
        pool: &PgPool,
        auth: &AuthUser,
        key: BatchKey,
        requested: Instant,
    ) -> Result<Plans, AppError> {
        let mut leader = None;
        let follower = {
            let mut reads = self.active.lock().unwrap();
            if let Some(reading) = reads.get(&key) {
                (requested <= reading.started).then(|| reading.sender.subscribe())
            } else {
                reads.insert(
                    key.clone(),
                    Reading {
                        started: Instant::now(),
                        sender: broadcast::channel(1).0,
                    },
                );
                leader = Some(Leader {
                    reads: self,
                    key: &key,
                    result: None,
                });
                None
            }
        };
        if let Some(mut receive) = follower
            && let Ok(plans) = receive.recv().await
        {
            tracing::info!(event = "study_batch_shared", plans = plans.len());
            return Ok(plans);
        }
        let plans: Plans = batch::load(
            pool,
            auth,
            &key.lists,
            &key.tasks,
            batch::View::Board(&self.fingerprints),
        )
        .await?
        .into_iter()
        .map(Arc::new)
        .collect();
        if let Some(mut leader) = leader {
            leader.result = Some(plans.clone());
        }
        Ok(plans)
    }
}
