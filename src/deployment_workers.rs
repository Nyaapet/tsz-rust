//! The deployment slot file selects a worker owner without restarting the API.

use std::{fs::File, future::Future, path::PathBuf, time::Duration};

use tokio::{sync::watch, task::JoinSet, time};

pub(crate) struct Workers {
    stop: watch::Receiver<bool>,
    tasks: JoinSet<()>,
}

impl Workers {
    pub(crate) fn spawn<F, Fut>(&mut self, name: &'static str, run: F)
    where
        F: FnOnce(watch::Receiver<bool>) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.tasks.spawn(crate::safe_log::supervise_worker(
            name,
            run(self.stop.clone()),
        ));
    }
}

/// Wait before taking the next batch. Work already in progress finishes its
/// commit or retry path before process shutdown can release ownership.
pub(crate) async fn next(
    stop: &mut watch::Receiver<bool>,
    tick: impl Future<Output = impl Sized>,
) -> bool {
    if *stop.borrow() {
        return false;
    }
    tokio::select! {
        biased;
        _ = stop.changed() => false,
        _ = tick => true,
    }
}

pub(crate) async fn run(
    state: crate::state::AppState,
    port: u16,
    owner_file: Option<PathBuf>,
    mut stop: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let _lock = if let Some(owner_file) = owner_file {
        let lock = File::open(owner_file.with_extension("lock"))?;
        let selected = port.to_string();
        let mut interval = time::interval(Duration::from_millis(250));
        loop {
            if !next(&mut stop, interval.tick()).await {
                return Ok(());
            }
            if std::fs::read_to_string(&owner_file)?.trim() == selected {
                match lock.try_lock() {
                    Ok(()) => break Some(lock),
                    Err(std::fs::TryLockError::WouldBlock) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
    } else {
        None
    };

    let mut workers = Workers {
        stop,
        tasks: JoinSet::new(),
    };
    tracing::info!(port, event = "deployment_workers_started");
    crate::learning_tasks::plans::run_board_worker(state.pool.clone(), &mut workers);
    crate::learning_memory::retention::run_worker(state.pool.clone(), &mut workers);
    crate::learning_tasks::question::structured::run_multiselect_review_worker(
        state.clone(),
        &mut workers,
    );
    crate::account_deletion::worker::run_worker(state.pool.clone(), &mut workers);
    crate::avatar::cleanup::run_worker(state.clone(), &mut workers);
    crate::teacher_certification::cleanup::run_worker(state.clone(), &mut workers);
    crate::speech::preview::run_worker(state.pool.clone(), &mut workers);
    crate::dictation_batches::run_worker(state.clone(), &mut workers);
    crate::speech::audio_updates::run_worker(state.clone(), &mut workers);
    crate::lexicon_next::assistant_tasks::run_worker(state.clone(), &mut workers);
    crate::wordlists::custom_audio::worker::run_worker(state.clone(), &mut workers);
    crate::lexicon::audio_assets::run_worker(
        state.pool.clone(),
        state
            .object_storage
            .get(&"audio".parse().expect("constant storage space"))
            .ok(),
        &mut workers,
    );
    while workers.tasks.join_next().await.is_some() {}
    tracing::info!(port, event = "deployment_workers_drained");
    Ok(())
}
