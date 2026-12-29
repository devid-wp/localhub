//! Live notifications share the device views and the established role checks.
//! The broadcast ring holds hints, never clipboard content or credentials.
use crate::{Database, Store, viewers::Overview};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse,
        sse::{Event, Sse},
    },
};
use futures_util::stream;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    convert::Infallible,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, broadcast, watch},
    time::{Interval, MissedTickBehavior},
};
use uuid::Uuid;

const RING: usize = 128;
const SUBSCRIBERS_PER_ROLE: usize = 16;

#[derive(Clone, Copy)]
pub enum Change {
    Telemetry(Uuid),
    Capabilities(Uuid),
    Device(Uuid),
    OwnerRegistry(Uuid),
}

pub struct Events {
    tx: broadcast::Sender<Change>,
    owner: Arc<Semaphore>,
    viewer: Arc<Semaphore>,
    closing: watch::Sender<bool>,
}

impl Default for Events {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(RING);
        Self {
            tx,
            owner: Arc::new(Semaphore::new(SUBSCRIBERS_PER_ROLE)),
            viewer: Arc::new(Semaphore::new(SUBSCRIBERS_PER_ROLE)),
            closing: watch::channel(false).0,
        }
    }
}
impl Events {
    pub fn closing(&self) -> watch::Sender<bool> {
        self.closing.clone()
    }

    pub fn publish(&self, change: Change) {
        let _ = self.tx.send(change);
    }
}

#[derive(Clone, Copy)]
enum Scope {
    Owner,
    Viewer(Uuid),
}
impl Scope {
    fn owner(self) -> bool {
        matches!(self, Self::Owner)
    }

    fn valid(self, db: &Database) -> bool {
        match self {
            Self::Owner => true, // Loopback owner middleware authenticated the request.
            Self::Viewer(id) => db.viewers.credential_hash(id).is_some(),
        }
    }

    fn visible(self, db: &Database, id: Uuid) -> bool {
        (self.owner() && db.records.contains_key(&id))
            || db.entries.contains_key(&id)
            || db.registry.tokens.contains_key(&id)
    }

    fn device(self, db: &Database, id: Uuid, now: Duration) -> Value {
        if self.owner()
            && let Some(item) = db.inventory_item(id, now)
        {
            return item;
        }
        db.public_inventory_item(id, now)
    }

    fn states(self, db: &Database, now: Duration) -> BTreeMap<Uuid, &'static str> {
        let mut ids = db.ids();
        if self.owner() {
            ids.extend(db.records.keys());
        }
        ids.into_iter()
            .map(|id| (id, db.lifecycle(id, now)))
            .collect()
    }
}

fn event(name: &'static str, data: Value) -> Event {
    Event::default().event(name).data(data.to_string())
}

struct Feed {
    db: Store,
    scope: Scope,
    rx: broadcast::Receiver<Change>,
    _permit: OwnedSemaphorePermit,
    tick: Interval,
    closing: watch::Receiver<bool>,
    initial: Option<Event>,
    pending: VecDeque<Event>,
    states: BTreeMap<Uuid, &'static str>,
    storage: bool,
    done: bool,
}

impl Feed {
    async fn next(&mut self) -> Option<Event> {
        if self.done || *self.closing.borrow() {
            return None;
        }
        if let Some(initial) = self.initial.take() {
            return self.scope.valid(&*self.db.read().await).then_some(initial);
        }
        loop {
            if let Some(item) = self.pending.pop_front() {
                return self.scope.valid(&*self.db.read().await).then_some(item);
            }
            tokio::select! {
                biased;
                _ = self.closing.changed() => return None,
                _ = self.tick.tick() => {
                    let db = self.db.read().await;
                    if !self.scope.valid(&db) {
                        return None;
                    }
                    let now = localhub_core::boottime();
                    let states = self.scope.states(&db, now);
                    for (&id, state) in &states {
                        if self.states.get(&id) != Some(state) {
                            self.pending.push_back(event("device", self.scope.device(&db, id, now)));
                        }
                    }
                    for id in self.states.keys().filter(|id| !states.contains_key(id)) {
                        self.pending.push_back(event("device", json!({"device_id":id,"state":"removed"})));
                    }
                    self.states = states;
                    let storage = db.history.ready();
                    if storage != self.storage {
                        self.storage = storage;
                        self.pending.push_back(event("hub", json!({"storage_ready":storage})));
                    }
                }
                message = self.rx.recv() => {
                    let db = self.db.read().await;
                    if !self.scope.valid(&db) {
                        return None;
                    }
                    let now = localhub_core::boottime();
                    match message {
                        Ok(Change::Telemetry(id)) if self.scope.visible(&db, id) => {
                            let view = Overview::from_snapshot(id, db.entries.get(&id), now);
                            return Some(event("telemetry", json!(view)));
                        }
                        Ok(Change::Capabilities(id)) if self.scope.visible(&db, id) => {
                            return Some(event("capabilities", self.scope.device(&db, id, now)));
                        }
                        Ok(Change::Device(id)) if self.scope.visible(&db, id) => {
                            return Some(event("device", self.scope.device(&db, id, now)));
                        }
                        Ok(Change::OwnerRegistry(id)) if self.scope.owner() => {
                            return Some(event("registry", db.inventory_item(id, now)
                                .unwrap_or_else(|| json!({"device_id":id,"state":"removed"}))));
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            self.done = true;
                            return Some(event("resync", json!({"reason":"lagged"})));
                        }
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        }
    }
}

async fn open(db: Store, scope: Scope) -> Result<impl IntoResponse, StatusCode> {
    let current = db.read().await;
    if !scope.valid(&current) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let permit = if scope.owner() {
        &current.events.owner
    } else {
        &current.events.viewer
    }
    .clone()
    .try_acquire_owned()
    .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    // Subscribe and capture the initial view under the same read lock as publishers.
    let rx = current.events.tx.subscribe();
    let closing = current.events.closing.subscribe();
    let now = localhub_core::boottime();
    let states = scope.states(&current, now);
    let storage = current.history.ready();
    let initial = event(
        "snapshot",
        json!({
            "devices": states.keys().map(|&id| scope.device(&current, id, now)).collect::<Vec<_>>(),
            "storage_ready": storage,
        }),
    );
    drop(current);
    let mut tick = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(1),
        Duration::from_secs(1),
    );
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let feed = Feed {
        db,
        scope,
        rx,
        _permit: permit,
        tick,
        closing,
        initial: Some(initial),
        pending: VecDeque::new(),
        states,
        storage,
        done: false,
    };
    let body = stream::unfold(feed, |mut feed| async move {
        feed.next()
            .await
            .map(|item| (Ok::<_, Infallible>(item), feed))
    });
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Sse::new(body).keep_alive(axum::response::sse::KeepAlive::default()),
    ))
}

pub async fn owner(State(db): State<Store>) -> Result<impl IntoResponse, StatusCode> {
    open(db, Scope::Owner).await
}

pub async fn viewer(
    State(db): State<Store>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    let token = crate::bearer(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let id = db
        .read()
        .await
        .viewers
        .token_id(token)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    open(db, Scope::Viewer(id)).await
}

#[tokio::test]
async fn slow_subscriber_lags_instead_of_growing_the_ring() {
    let events = Events::default();
    let mut slow = events.tx.subscribe();
    for _ in 0..RING * 2 {
        events.publish(Change::Telemetry(Uuid::nil()));
    }
    assert!(matches!(
        slow.recv().await,
        Err(broadcast::error::RecvError::Lagged(_))
    ));
}
