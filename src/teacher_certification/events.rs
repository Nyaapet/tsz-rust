//! Commit-scoped hints only. The authenticated paginated endpoint owns all data.
use crate::{
    auth::extract::{AccessExpiry, AuthUser, check_account},
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{
    Extension,
    extract::State,
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
};
use futures_util::{StreamExt, stream};
use sqlx::{PgPool, postgres::PgListener};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

type Clients = Mutex<HashMap<Uuid, watch::Sender<()>>>;

// The listener owns the only long-lived strong reference. Losing LISTEN drops
// every sender, so a healthy HTTP connection cannot mask a broken upstream.
#[derive(Clone)]
pub(crate) struct Hub {
    presence: super::presence::Presence,
    clients: Arc<tokio::sync::Mutex<Weak<Clients>>>,
    stop: watch::Sender<bool>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            presence: Default::default(),
            clients: Default::default(),
            stop: watch::channel(false).0,
        }
    }
}

impl Hub {
    pub(crate) fn online_ids(&self) -> std::collections::HashSet<Uuid> {
        self.presence.snapshot()
    }

    pub(crate) fn stop(&self) {
        self.stop.send_replace(true);
    }

    async fn subscribe(&self, pool: &PgPool, id: Uuid) -> Result<Subscription, sqlx::Error> {
        let mut shared = self.clients.lock().await;
        let clients = if let Some(clients) = shared.upgrade() {
            clients
        } else {
            let mut listener = PgListener::connect_with(pool).await?;
            listener.eager_reconnect(false);
            listener.listen("tsz_notification_changed").await?;
            let clients = Arc::new(Clients::default());
            *shared = Arc::downgrade(&clients);
            tokio::spawn(listen(listener, clients.clone(), self.stop.subscribe()));
            clients
        };
        let rx = clients
            .lock()
            .unwrap()
            .entry(id)
            .or_insert_with(|| watch::channel(()).0)
            .subscribe();
        Ok(Subscription {
            rx,
            _registration: Registration {
                clients: Arc::downgrade(&clients),
                id,
            },
        })
    }
}

async fn listen(mut listener: PgListener, clients: Arc<Clients>, mut stop: watch::Receiver<bool>) {
    while !*stop.borrow_and_update() {
        tokio::select! {
            _ = stop.changed() => return,
            result = listener.try_recv() => {
                let Ok(Some(event)) = result else {
                    tracing::warn!(event = "notification_listener_disconnected");
                    return;
                };
                if let Ok(id) = event.payload().parse::<Uuid>()
                    && let Some(tx) = clients.lock().unwrap().get(&id)
                {
                    tx.send_replace(());
                }
            }
        }
    }
}

struct Subscription {
    // Field order matters: release the receiver before checking the count.
    rx: watch::Receiver<()>,
    _registration: Registration,
}

struct Registration {
    clients: Weak<Clients>,
    id: Uuid,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(clients) = self.clients.upgrade() {
            let mut clients = clients.lock().unwrap();
            if clients
                .get(&self.id)
                .is_some_and(|tx| tx.receiver_count() == 0)
            {
                clients.remove(&self.id);
            }
        }
    }
}

/// Bearer-authenticated SSE. ready requests a catch-up read; changed is a hint,
/// not a notification payload. Reconnect after EOF and re-read the list.
#[utoipa::path(get,path="/api/v1/me/notifications/events",tag="notifications",
 responses((status=200,body=String,content_type="text/event-stream"),(status=401),(status=403),(status=503)),security(("bearer_auth"=[])))]
pub(crate) async fn subscribe(
    State(state): State<AppState>,
    auth: AuthUser,
    Extension(expiry): Extension<AccessExpiry>,
) -> Result<Response, AppError> {
    let sub = state
        .notification_hub
        .subscribe(&state.pool, auth.subject)
        .await
        .map_err(|e| {
            AppError::unavailable_with_source(
                ErrorCode::ServiceUnavailable,
                "notification stream unavailable",
                e,
            )
        })?;
    let seconds = (expiry.0 - chrono::Utc::now().timestamp()).clamp(0, 300);
    if seconds == 0 {
        return Err(AppError::unauthorized(
            ErrorCode::InvalidToken,
            "invalid token",
        ));
    }
    let expires = tokio::time::Instant::now() + Duration::from_secs(seconds as u64);
    let ready = stream::once(async { Ok::<_, Infallible>(Event::default().data("ready")) });
    let connection = state.notification_hub.presence.connect(auth.subject);
    let changes = stream::unfold(
        (sub, state.pool, auth, connection),
        move |(mut sub, pool, auth, connection)| async move {
            tokio::time::timeout_at(expires, async {
                sub.rx.changed().await.ok()?;
                check_account(&pool, &auth, true).await.ok()
            })
            .await
            .ok()??;
            Some((
                Ok::<_, Infallible>(Event::default().data("changed")),
                (sub, pool, auth, connection),
            ))
        },
    );
    let stream = Sse::new(ready.chain(changes)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    );
    Ok((
        [
            ("cache-control", "private, no-store, no-transform"),
            ("x-accel-buffering", "no"),
        ],
        stream,
    )
        .into_response())
}
