//! Single-process presence follows the authenticated HTTP stream, independently
//! of the lifetime of the shared PostgreSQL listener.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

const GRACE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Connections {
    active: HashMap<Uuid, usize>,
    recent: VecDeque<(Instant, Uuid)>,
}

impl Connections {
    // Expire on writes too, even if nobody opens the admin list.
    fn prune(&mut self, now: Instant) {
        while self.recent.front().is_some_and(|(until, _)| *until <= now) {
            self.recent.pop_front();
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Presence(Arc<Mutex<Connections>>);

impl Presence {
    pub(super) fn connect(&self, id: Uuid) -> Connection {
        let mut state = self.0.lock().unwrap();
        *state.active.entry(id).or_default() += 1;
        Connection(self.clone(), id)
    }

    pub(super) fn snapshot(&self) -> HashSet<Uuid> {
        let mut state = self.0.lock().unwrap();
        state.prune(Instant::now());
        state
            .active
            .keys()
            .copied()
            .chain(state.recent.iter().map(|(_, id)| *id))
            .collect()
    }
}

pub(super) struct Connection(Presence, Uuid);

impl Drop for Connection {
    fn drop(&mut self) {
        let Self(presence, id) = self;
        let mut state = presence.0.lock().unwrap();
        let count = state.active.get_mut(id).expect("registered stream");
        *count -= 1;
        if *count == 0 {
            state.active.remove(id);
            let now = Instant::now();
            state.prune(now);
            state.recent.push_back((now + GRACE, *id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn presence_expires_only_after_last_disconnect_and_survives_reconnect() {
        let presence = Presence::default();
        let id = Uuid::now_v7();
        let a = presence.connect(id);
        let b = presence.connect(id);
        assert_eq!(presence.snapshot(), HashSet::from([id]));
        drop(a);
        advance(GRACE).await;
        assert!(presence.snapshot().contains(&id));
        drop(b);
        advance(Duration::from_secs(29)).await;
        assert!(presence.snapshot().contains(&id));
        let c = presence.connect(id);
        advance(Duration::from_secs(2)).await;
        assert!(presence.snapshot().contains(&id));
        drop(c);
        advance(GRACE).await;
        assert!(presence.snapshot().is_empty());
    }
}
