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
    started: std::sync::OnceLock<Instant>,
    sender: broadcast::Sender<Plans>,
}

#[derive(Default)]
pub(crate) struct BoardReads {
    active: Mutex<HashMap<BatchKey, Arc<Reading>>>,
    pub(super) fingerprints: Arc<BoardFingerprints>,
}

struct Leader<'a> {
    reads: &'a BoardReads,
    key: &'a BatchKey,
    reading: Arc<Reading>,
    result: Option<Plans>,
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        // Closing the channel also releases followers after cancellation or failure.
        let mut reads = self.reads.active.lock().unwrap();
        if reads
            .get(self.key)
            .is_some_and(|r| Arc::ptr_eq(r, &self.reading))
        {
            reads.remove(self.key);
        }
        drop(reads);
        if let Some(plans) = self.result.take() {
            let _ = self.reading.sender.send(plans);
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
            if let Some(reading) = reads.get(&key)
                && reading
                    .started
                    .get()
                    .is_none_or(|started| requested <= *started)
            {
                Some(reading.sender.subscribe())
            } else {
                // A post-write reader must not join an earlier snapshot. Let it
                // lead the next batch without detaching existing subscribers.
                let reading = Arc::new(Reading {
                    started: Default::default(),
                    sender: broadcast::channel(1).0,
                });
                reads.insert(key.clone(), reading.clone());
                leader = Some(Leader {
                    reads: self,
                    key: &key,
                    reading,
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
        if let Some(leader) = &leader {
            // Gather a burst before taking a connection or establishing a snapshot.
            if key.tasks.len() > 1 {
                tokio::time::sleep(std::time::Duration::from_millis(4)).await;
            }
            leader.reading.started.get_or_init(Instant::now);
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
