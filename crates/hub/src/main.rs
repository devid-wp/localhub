mod cli;
mod history;
mod registry;
mod tls;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use localhub_core::{Error, Snapshot, now_ms};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::RwLock;
use uuid::Uuid;

struct Entry {
    snapshot: Snapshot,
    last_seen_ms: u64,
    received: Instant,
    timeout: Duration,
}
#[derive(serde::Serialize)]
struct Device {
    device_id: Uuid,
    snapshot: Option<Snapshot>,
    last_seen_ms: Option<u64>,
    online: bool,
}
impl Entry {
    fn view(&self, now: Instant) -> Device {
        Device {
            device_id: self.snapshot.device_id,
            snapshot: Some(self.snapshot.clone()),
            last_seen_ms: Some(self.last_seen_ms),
            online: now.duration_since(self.received) < self.timeout,
        }
    }
}
struct Database {
    lan: Option<std::net::SocketAddrV4>,
    history: history::History,
    entries: BTreeMap<Uuid, Entry>,
    registry: registry::Registry,
}
impl Database {
    fn ids(&self) -> std::collections::BTreeSet<Uuid> {
        self.entries
            .keys()
            .chain(self.registry.tokens.keys())
            .copied()
            .collect()
    }
    fn len(&self) -> usize {
        self.ids().len()
    }
    fn view(&self, id: Uuid, now: Instant) -> Device {
        self.entries
            .get(&id)
            .map(|e| e.view(now))
            .unwrap_or(Device {
                device_id: id,
                snapshot: None,
                last_seen_ms: None,
                online: false,
            })
    }
}
type Store = Arc<RwLock<Database>>;
fn bearer(headers: &HeaderMap) -> Option<&[u8]> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let token = values.next()?.as_bytes().strip_prefix(b"Bearer ")?;
    values.next().is_none().then_some(token)
}

async fn limit_lan(
    State(db): State<Store>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if !matches!(peer.ip(),std::net::IpAddr::V4(ip) if ip.is_private()||ip.is_loopback()) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !db.write().await.registry.allow_peer(peer.ip()) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    Ok(next.run(req).await)
}
fn authorized_device(db: &Database, headers: &HeaderMap, id: Uuid) -> bool {
    bearer(headers)
        .map(localhub_core::fingerprint)
        .is_some_and(|hash| {
            db.registry
                .tokens
                .get(&id)
                .is_some_and(|expected| bool::from(expected.as_bytes().ct_eq(hash.as_bytes())))
        })
}
async fn identity(State(db): State<Store>, Path(id): Path<Uuid>, headers: HeaderMap) -> StatusCode {
    let db = db.read().await;
    if authorized_device(&db, &headers, id) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}
async fn remote(
    State(db): State<Store>,
    headers: HeaderMap,
    Json(snapshot): Json<Snapshot>,
) -> StatusCode {
    let mut db = db.write().await;
    if !authorized_device(&db, &headers, snapshot.device_id) {
        return StatusCode::UNAUTHORIZED;
    }
    if db
        .entries
        .get(&snapshot.device_id)
        .is_some_and(|e| snapshot.sampled_at_ms <= e.snapshot.sampled_at_ms)
    {
        return StatusCode::CONFLICT;
    }
    // Keep the credential check and insertion under one lock so revocation cannot race them.
    record(&mut db, headers, snapshot)
}
async fn submit(
    State(db): State<Store>,
    headers: HeaderMap,
    Json(snapshot): Json<Snapshot>,
) -> StatusCode {
    let mut db = db.write().await;
    if db.registry.tokens.contains_key(&snapshot.device_id) {
        return StatusCode::FORBIDDEN;
    }
    record(&mut db, headers, snapshot)
}
fn record(db: &mut Database, headers: HeaderMap, snapshot: Snapshot) -> StatusCode {
    let Some(timeout) = heartbeat(&headers) else {
        return StatusCode::BAD_REQUEST;
    };
    if !snapshot.valid() || now_ms().saturating_sub(snapshot.sampled_at_ms) > 60000 {
        return StatusCode::UNPROCESSABLE_ENTITY;
    }
    if db.len() >= 256 && !db.ids().contains(&snapshot.device_id) {
        return StatusCode::INSUFFICIENT_STORAGE;
    }
    let at = now_ms();
    db.history.record(&snapshot, at);
    db.entries.insert(
        snapshot.device_id,
        Entry {
            snapshot,
            last_seen_ms: at,
            received: Instant::now(),
            timeout,
        },
    );
    StatusCode::NO_CONTENT
}
async fn devices(State(db): State<Store>) -> Json<Vec<Device>> {
    let db = db.read().await;
    let now = Instant::now();
    Json(db.ids().into_iter().map(|id| db.view(id, now)).collect())
}
async fn device(State(db): State<Store>, Path(id): Path<Uuid>) -> Result<Json<Device>, StatusCode> {
    let db = db.read().await;
    db.ids()
        .contains(&id)
        .then(|| Json(db.view(id, Instant::now())))
        .ok_or(StatusCode::NOT_FOUND)
}
async fn authorize(
    State((token, db)): State<(Arc<String>, Store)>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if !db.write().await.registry.owner.allow(600) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let supplied = bearer(req.headers()).ok_or(StatusCode::UNAUTHORIZED)?;
    if !bool::from(
        token
            .as_bytes()
            .ct_eq(localhub_core::fingerprint(supplied).as_bytes()),
    ) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(req).await)
}
fn app(token: String, db: Store) -> Router {
    Router::new()
        .route("/api/v1/metrics", post(submit))
        .route("/api/v1/devices", get(devices))
        .route("/api/v1/devices/{id}", get(device))
        .route("/api/v1/devices/{id}/history", get(history::query))
        .route("/admin/history", get(history::status))
        .route("/admin/code", post(registry::issue))
        .route("/admin/devices", get(registry::list))
        .route(
            "/admin/devices/{id}",
            axum::routing::delete(registry::revoke),
        )
        .layer(DefaultBodyLimit::max(16384))
        .route_layer(middleware::from_fn_with_state(
            (
                Arc::new(localhub_core::fingerprint(token.as_bytes())),
                db.clone(),
            ),
            authorize,
        ))
        .route("/health", get(|| async { "ok" }))
        .with_state(db)
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let args = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string().map_err(|_| "invalid argument"))
        .collect::<Result<Vec<_>, _>>()?;
    if !args.is_empty() {
        return cli::admin(&args).await;
    }
    let dir = localhub_core::private_dir("hub")?;
    let lock = std::fs::File::open(&dir)?;
    lock.try_lock().map_err(|_| "hub state already in use")?;
    let history = history::History::start(dir.join("history.sqlite3"))?;
    let lan = std::env::var("LOCALHUB_LAN_ADDR")
        .ok()
        .map(|s| s.parse())
        .transpose()?;
    let db = Arc::new(RwLock::new(Database {
        lan,
        history: history.clone(),
        entries: BTreeMap::new(),
        registry: registry::Registry::load(dir.join("devices.json"))?,
    }));
    let router = app(localhub_core::token()?, db.clone());
    let listener = tokio::net::TcpListener::bind(localhub_core::address()?).await?;
    eprintln!("Listening on {}", listener.local_addr()?);
    let local = axum::serve(listener, router);
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let shutdown = async {
        tokio::select! {_=terminate.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
    };
    let serve = async move {
        if let Some(addr) = lan {
            let config = tls::configure(&dir, addr).await?;
            let lan = Router::new()
                .route("/health", get(|| async { "ok" }))
                .route("/api/v1/metrics", post(remote))
                .route("/api/v1/identity/{id}", axum::routing::head(identity))
                .route("/api/v1/pair", post(registry::pair))
                .layer(DefaultBodyLimit::max(16384))
                .layer(middleware::from_fn_with_state(db.clone(), limit_lan))
                .with_state(db);
            let server = axum_server::bind_rustls(std::net::SocketAddr::V4(addr), config)
                .serve(lan.into_make_service_with_connect_info::<std::net::SocketAddr>());
            tokio::select! {r=local=>r?,r=server=>r?}
        } else {
            local.await?;
        }
        Ok::<(), Error>(())
    };
    tokio::select! {r=serve=>r?,_=shutdown=>{}}
    history.shutdown().await;
    Ok(())
}
fn heartbeat(headers: &HeaderMap) -> Option<Duration> {
    let seconds = match headers.get("x-localhub-interval") {
        None => 3,
        Some(v) => v.to_str().ok()?.parse::<u64>().ok()?,
    };
    (1..=86400)
        .contains(&seconds)
        .then(|| Duration::from_secs(seconds + (seconds * 2 + 1).clamp(7, 60)))
}
#[test]
fn slow_interval() {
    let mut headers = HeaderMap::new();
    headers.insert("x-localhub-interval", "120".parse().unwrap());
    assert_eq!(heartbeat(&headers), Some(Duration::from_secs(180)));
    headers.insert("x-localhub-interval", "86401".parse().unwrap());
    assert_eq!(heartbeat(&headers), None);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expiry() {
        let received = Instant::now();
        let entry = Entry {
            timeout: heartbeat(&HeaderMap::new()).unwrap(),
            received,
            last_seen_ms: 1,
            snapshot: Snapshot {
                version: 1,
                device_id: Uuid::new_v4(),
                sampled_at_ms: 1,
                hostname: None,
                os: None,
                kernel: None,
                uptime_seconds: None,
                cpu_percent: None,
                ram: None,
                swap: None,
                root_disk: None,
                nvidia: None,
                advanced: None,
            },
        };
        assert!(entry.view(received + Duration::from_secs(9)).online);
        assert!(!entry.view(received + Duration::from_secs(10)).online);
    }
}
