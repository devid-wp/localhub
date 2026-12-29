use crate::{Database, Store, authorized_device, bearer, registry::Budget};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use localhub_core::{
    Error, atomic_write, boottime,
    clipboard::{
        AGENT_ID_HEADER, Incoming, Kind, MAX_TEXT, Peer, Recipient, TTL_MS, WINDOW_HEADER,
    },
    private_read,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::Notify;
use uuid::Uuid;

const LIMIT: usize = 32;
const PER_PEER: usize = 4;
const REPLAY_LIMIT: usize = 256;

#[derive(Deserialize, Serialize)]
struct Grant {
    peer: Peer,
    hash: String,
}

struct Message {
    id: Uuid,
    from: Peer,
    to: Peer,
    text: String,
    deadline: u64,
}

#[derive(Default)]
struct Rates {
    requests: Budget,
    sends: Budget,
}

pub struct Clipboard {
    path: PathBuf,
    grants: BTreeMap<Peer, String>,
    messages: VecDeque<Message>,
    seen: BTreeMap<(Peer, Uuid), u64>,
    rates: BTreeMap<Peer, Rates>,
    epoch: Uuid,
    wake: Arc<Notify>,
}

fn clock() -> u64 {
    boottime().as_millis() as u64
}

impl Clipboard {
    pub fn load(path: PathBuf, hash: impl Fn(Peer) -> Option<String>) -> Result<Self, Error> {
        let items: Vec<Grant> = if path.try_exists()? {
            serde_json::from_slice(&private_read(&path)?).map_err(|_| "invalid clipboard grants")?
        } else {
            Vec::new()
        };
        if items.len() > 320
            || items.iter().any(|grant| {
                grant.peer.id.is_nil()
                    || grant.hash.len() != 64
                    || !grant.hash.bytes().all(|ch| ch.is_ascii_hexdigit())
            })
        {
            return Err("invalid clipboard grants".into());
        }
        let grants = items
            .into_iter()
            .filter(|g| hash(g.peer).as_ref() == Some(&g.hash))
            .map(|g| (g.peer, g.hash))
            .collect();
        Ok(Self {
            path,
            grants,
            messages: VecDeque::new(),
            seen: BTreeMap::new(),
            rates: BTreeMap::new(),
            epoch: Uuid::new_v4(),
            wake: Arc::new(Notify::new()),
        })
    }

    fn save(&self, grants: &BTreeMap<Peer, String>) -> Result<(), StatusCode> {
        let rows: Vec<_> = grants
            .iter()
            .map(|(&peer, hash)| Grant {
                peer,
                hash: hash.clone(),
            })
            .collect();
        let data = serde_json::to_vec(&rows).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        atomic_write(&self.path, &data).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }

    pub fn remove_peer(&mut self, peer: Peer) {
        self.grants.remove(&peer);
        self.rates.remove(&peer);
        self.messages.retain(|m| m.from != peer && m.to != peer);
    }

    fn prune(&mut self, now: u64) {
        self.messages.retain(|m| m.deadline > now);
        self.seen.retain(|_, deadline| *deadline > now);
    }

    fn window(&self, now: u64) -> String {
        format!("{}:{now}", self.epoch)
    }

    fn valid_window(&self, window: &str, now: u64) -> bool {
        window.split_once(':').is_some_and(|(epoch, issued)| {
            epoch.parse::<Uuid>() == Ok(self.epoch)
                && issued
                    .parse::<u64>()
                    .is_ok_and(|issued| issued <= now && now - issued < TTL_MS)
        })
    }

    fn enqueue(
        &mut self,
        from: Peer,
        to: Peer,
        id: Uuid,
        text: String,
        window: &str,
        now: u64,
    ) -> Result<Uuid, StatusCode> {
        self.prune(now);
        if !self.valid_window(window, now) || self.seen.contains_key(&(from, id)) {
            return Err(StatusCode::CONFLICT);
        }
        if self.messages.len() >= LIMIT
            || self.seen.len() >= REPLAY_LIMIT
            || self.messages.iter().filter(|m| m.to == to).count() >= PER_PEER
            || self.messages.iter().filter(|m| m.from == from).count() >= PER_PEER
            || !self.rates.entry(from).or_default().sends.allow(8)
        {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let deadline = now + TTL_MS;
        let message = Uuid::new_v4();
        self.messages.push_back(Message {
            id: message,
            from,
            to,
            text,
            deadline,
        });
        self.seen.insert((from, id), deadline);
        self.wake.notify_one();
        Ok(message)
    }

    // Message IDs are client-generated, so also bind every lookup to the authenticated recipient.
    fn find(&mut self, to: Peer, id: Uuid, now: u64) -> Result<usize, StatusCode> {
        self.prune(now);
        self.messages
            .iter()
            .position(|m| m.to == to && m.id == id)
            .ok_or(StatusCode::NOT_FOUND)
    }
}

pub async fn cleanup(db: Store) {
    let wake = db.read().await.clipboard.wake.clone();
    loop {
        let active = {
            let mut db = db.write().await;
            db.clipboard.prune(clock());
            !db.clipboard.seen.is_empty()
        };
        if active {
            tokio::time::sleep(Duration::from_secs(1)).await;
        } else {
            wake.notified().await;
        }
    }
}

impl Database {
    fn clip_hash(&self, peer: Peer) -> Option<&str> {
        match peer.kind {
            Kind::Agent => self.registry.tokens.get(&peer.id).map(String::as_str),
            Kind::Viewer => self.viewers.credential_hash(peer.id),
        }
    }

    pub(super) fn clip_granted(&self, peer: Peer) -> bool {
        self.clipboard
            .grants
            .get(&peer)
            .is_some_and(|hash| self.clip_hash(peer) == Some(hash))
    }

    fn clip_identity(&self, headers: &HeaderMap) -> Result<Peer, StatusCode> {
        let mut agent_ids = headers.get_all(AGENT_ID_HEADER).iter();
        if let Some(header) = agent_ids.next() {
            let id = header
                .to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or(StatusCode::UNAUTHORIZED)?;
            if agent_ids.next().is_none() && authorized_device(self, headers, id) {
                return Ok(Peer {
                    kind: Kind::Agent,
                    id,
                });
            }
        } else if let Some(id) = bearer(headers).and_then(|token| self.viewers.token_id(token)) {
            return Ok(Peer {
                kind: Kind::Viewer,
                id,
            });
        }
        Err(StatusCode::UNAUTHORIZED)
    }

    fn clip_actor(&mut self, headers: &HeaderMap) -> Result<Peer, StatusCode> {
        let peer = self.clip_identity(headers)?;
        if !self
            .clipboard
            .rates
            .entry(peer)
            .or_default()
            .requests
            .allow(80)
        {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        Ok(peer)
    }

    fn clip_authorized(&mut self, headers: &HeaderMap) -> Result<Peer, StatusCode> {
        let peer = self.clip_actor(headers)?;
        self.clip_granted(peer)
            .then_some(peer)
            .ok_or(StatusCode::FORBIDDEN)
    }

    fn clip_recipient(&self, peer: Peer) -> Recipient {
        let label = match peer.kind {
            Kind::Agent => self
                .entries
                .get(&peer.id)
                .and_then(|e| e.snapshot.hostname.as_deref()),
            Kind::Viewer => self.viewers.label(peer.id),
        };
        Recipient {
            peer,
            label: label
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{} {}", peer.kind.as_str(), &peer.id.to_string()[..8])),
        }
    }
}

pub async fn grant(
    State(db): State<Store>,
    Path((kind, id)): Path<(Kind, Uuid)>,
) -> Result<StatusCode, StatusCode> {
    let mut db = db.write().await;
    let peer = Peer { kind, id };
    let hash = db.clip_hash(peer).ok_or(StatusCode::NOT_FOUND)?.to_owned();
    let mut next = db.clipboard.grants.clone();
    next.insert(peer, hash);
    db.clipboard.save(&next)?;
    db.clipboard.grants = next;
    if kind == Kind::Agent {
        db.events.publish(crate::events::Change::OwnerRegistry(id));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn revoke(
    State(db): State<Store>,
    Path((kind, id)): Path<(Kind, Uuid)>,
) -> Result<StatusCode, StatusCode> {
    let mut db = db.write().await;
    let peer = Peer { kind, id };
    let mut next = db.clipboard.grants.clone();
    next.remove(&peer).ok_or(StatusCode::NOT_FOUND)?;
    db.clipboard.save(&next)?;
    db.clipboard.remove_peer(peer);
    if kind == Kind::Agent {
        db.events.publish(crate::events::Change::OwnerRegistry(id));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn grants(State(db): State<Store>) -> Json<Vec<Recipient>> {
    let db = db.read().await;
    Json(
        db.clipboard
            .grants
            .keys()
            .filter(|&&p| db.clip_granted(p))
            .map(|&p| db.clip_recipient(p))
            .collect(),
    )
}

async fn status(
    State(db): State<Store>,
    headers: HeaderMap,
) -> Result<Json<localhub_core::clipboard::State>, StatusCode> {
    let mut db = db.write().await;
    let peer = db.clip_actor(&headers)?;
    let now = clock();
    db.clipboard.prune(now);
    let enabled = db.clip_granted(peer);
    let mut status = localhub_core::clipboard::State {
        enabled,
        recipients: Vec::new(),
        incoming: Vec::new(),
        send_window: None,
    };
    if enabled {
        status.recipients = db
            .clipboard
            .grants
            .keys()
            .filter(|&&p| p != peer && db.clip_granted(p))
            .map(|&p| db.clip_recipient(p))
            .collect();
        status.incoming = db
            .clipboard
            .messages
            .iter()
            .filter(|m| m.to == peer && db.clip_granted(m.from))
            .map(|m| Incoming {
                id: m.id,
                sender: db.clip_recipient(m.from),
                bytes: m.text.len(),
                remaining_ms: m.deadline - now,
            })
            .collect();
        status.send_window = Some(db.clipboard.window(now));
    }
    Ok(Json(status))
}

async fn send(
    State(db): State<Store>,
    Path((kind, id, message)): Path<(Kind, Uuid, Uuid)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let mut db = db.write().await;
    let from = db.clip_authorized(&headers)?;
    let to = Peer { kind, id };
    if from == to || !db.clip_granted(to) {
        return Err(StatusCode::NOT_FOUND);
    }
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("text/plain; charset=utf-8")
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if message.is_nil() || body.is_empty() || body.len() > MAX_TEXT {
        return Err(StatusCode::BAD_REQUEST);
    }
    let window = headers
        .get(WINDOW_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::CONFLICT)?;
    let text = std::str::from_utf8(&body)
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .to_owned();
    let id = db
        .clipboard
        .enqueue(from, to, message, text, window, clock())?;
    Ok((StatusCode::CREATED, Json(id)))
}

async fn preview(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    let mut db = db.write().await;
    let to = db.clip_authorized(&headers)?;
    let now = clock();
    let index = db.clipboard.find(to, id, now)?;
    let m = &db.clipboard.messages[index];
    Ok((
        [("x-localhub-remaining-ms", (m.deadline - now).to_string())],
        m.text.clone(),
    ))
}

async fn accept(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<String, StatusCode> {
    let mut db = db.write().await;
    let to = db.clip_authorized(&headers)?;
    let index = db.clipboard.find(to, id, clock())?;
    Ok(db.clipboard.messages.remove(index).unwrap().text)
}

async fn dismiss(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    let mut db = db.write().await;
    let to = db.clip_authorized(&headers)?;
    let index = db.clipboard.find(to, id, clock())?;
    db.clipboard.messages.remove(index);
    Ok(StatusCode::NO_CONTENT)
}

async fn no_cache(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

pub fn routes() -> Router<Store> {
    Router::new()
        .route("/clipboard/v1/state", get(status))
        .route("/clipboard/v1/outbox/{kind}/{id}/{message}", post(send))
        .route("/clipboard/v1/inbox/{id}", get(preview).delete(dismiss))
        .route("/clipboard/v1/inbox/{id}/accept", post(accept))
        .layer(DefaultBodyLimit::max(MAX_TEXT))
        .layer(middleware::map_response(no_cache))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> Peer {
        Peer {
            kind: Kind::Agent,
            id: Uuid::new_v4(),
        }
    }

    #[test]
    fn bounded_inboxes_expiry_and_replay() {
        let mut queue = Clipboard::load(
            std::env::temp_dir().join(Uuid::new_v4().to_string()),
            |_| None,
        )
        .unwrap();
        let start = 1_000;
        let window = queue.window(start);
        let mut active = Vec::new();
        for _ in 0..LIMIT / PER_PEER {
            let (from, to) = (peer(), peer());
            for _ in 0..PER_PEER {
                let request = Uuid::new_v4();
                let id = queue
                    .enqueue(from, to, request, "x".repeat(MAX_TEXT), &window, start)
                    .unwrap();
                active.push((from, to, request, id));
            }
            assert_eq!(
                queue.enqueue(from, to, Uuid::new_v4(), "x".into(), &window, start),
                Err(StatusCode::TOO_MANY_REQUESTS)
            );
        }
        assert_eq!(
            queue.messages.iter().map(|m| m.text.len()).sum::<usize>(),
            LIMIT * MAX_TEXT
        );
        assert_eq!(
            queue.enqueue(peer(), peer(), Uuid::new_v4(), "x".into(), &window, start),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        let (from, to, request, id) = active[0];
        assert_eq!(queue.find(peer(), id, start), Err(StatusCode::NOT_FOUND));
        let index = queue.find(to, id, start).unwrap();
        queue.messages.remove(index);
        assert_eq!(
            queue.enqueue(from, to, request, "x".into(), &window, start),
            Err(StatusCode::CONFLICT)
        );
        queue.remove_peer(to);
        assert!(queue.messages.iter().all(|m| m.to != to));
        let end = start + TTL_MS;
        assert_eq!(
            queue.find(active[5].1, active[5].3, end),
            Err(StatusCode::NOT_FOUND)
        );
        assert!(queue.messages.is_empty() && queue.seen.is_empty());
        assert_eq!(
            queue.enqueue(from, to, request, "x".into(), &window, end),
            Err(StatusCode::CONFLICT)
        );
        queue.epoch = Uuid::new_v4();
        assert!(!queue.valid_window(&window, start));
    }
}
