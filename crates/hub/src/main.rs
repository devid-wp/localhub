mod cli;
mod clipboard;
mod devices;
mod events;
mod history;
mod registry;
mod tls;
mod viewers;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use localhub_core::{Error, Snapshot, boottime, now_ms};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::RwLock;
use uuid::Uuid;

struct Entry {
    snapshot: Snapshot,
    last_seen_ms: u64,
    received: Duration,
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
    fn view(&self, now: Duration) -> Device {
        Device {
            device_id: self.snapshot.device_id,
            snapshot: Some(self.snapshot.clone()),
            last_seen_ms: Some(self.last_seen_ms),
            online: now.saturating_sub(self.received) < self.timeout,
        }
    }
}
struct Database {
    lan: Option<std::net::SocketAddrV4>,
    history: history::History,
    tls_dates: Option<tls::CertificateDates>,
    entries: BTreeMap<Uuid, Entry>,
    records: devices::Records,
    events: events::Events,
    registry: registry::Registry,
    viewers: viewers::Viewers,
    clipboard: clipboard::Clipboard,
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
    fn view(&self, id: Uuid, now: Duration) -> Device {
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
async fn identity(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<(StatusCode, [(&'static str, String); 1]), StatusCode> {
    let db = db.read().await;
    if !authorized_device(&db, &headers, id) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok((
        StatusCode::NO_CONTENT,
        [("x-localhub-server-time-ms", now_ms().to_string())],
    ))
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
    let id = snapshot.device_id;
    let fresh = db
        .entries
        .get(&id)
        .map(|entry| {
            (
                entry.snapshot.sampled_at_ms,
                boottime().saturating_sub(entry.received) < entry.timeout,
            )
        })
        .or_else(|| {
            let saved = db.records.get(&id)?;
            Some((
                saved.sampled_at_ms?,
                now_ms().saturating_sub(saved.last_seen_ms?) < 10_000,
            ))
        });
    if fresh.is_some_and(|(previous, live)| live && snapshot.sampled_at_ms <= previous) {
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
    if db.registry.tokens.contains_key(&snapshot.device_id)
        || db
            .records
            .get(&snapshot.device_id)
            .is_some_and(|r| r.kind == devices::Kind::Revoked)
    {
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
    let mut values = headers
        .get_all(localhub_core::collector_health::HEADER)
        .iter();
    let issues = match values.next() {
        Some(value) if values.next().is_none() => {
            let Some(issues) = value
                .to_str()
                .ok()
                .and_then(localhub_core::collector_health::parse)
            else {
                return StatusCode::BAD_REQUEST;
            };
            issues
        }
        None => Vec::new(),
        _ => return StatusCode::BAD_REQUEST,
    };
    let at = now_ms();
    let id = snapshot.device_id;
    let kind = if db.registry.tokens.contains_key(&id) {
        devices::Kind::Paired
    } else {
        devices::Kind::Local
    };
    let mut record = db
        .records
        .get(&id)
        .cloned()
        .unwrap_or_else(|| devices::Record::new(kind, at));
    let capabilities_changed = record.observe(&snapshot, at, issues);
    db.update_record(id, record);
    db.history.record(&snapshot, at);
    db.entries.insert(
        snapshot.device_id,
        Entry {
            snapshot,
            last_seen_ms: at,
            received: boottime(),
            timeout,
        },
    );
    db.events.publish(events::Change::Telemetry(id));
    if capabilities_changed {
        db.events.publish(events::Change::Capabilities(id));
    }
    StatusCode::NO_CONTENT
}
async fn devices(State(db): State<Store>) -> Json<Vec<Device>> {
    let db = db.read().await;
    let now = boottime();
    Json(db.ids().into_iter().map(|id| db.view(id, now)).collect())
}
async fn device(State(db): State<Store>, Path(id): Path<Uuid>) -> Result<Json<Device>, StatusCode> {
    let db = db.read().await;
    db.ids()
        .contains(&id)
        .then(|| Json(db.view(id, boottime())))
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
        .route("/api/v1/events", get(events::owner))
        .route("/api/v1/devices", get(devices))
        .route("/api/v1/devices/{id}", get(device))
        .route("/api/v1/devices/{id}/history", get(history::query))
        .route("/admin/history", get(history::status))
        .route("/api/v1/registry", get(devices::list))
        .route(
            "/api/v1/registry/{id}",
            get(devices::inspect)
                .post(devices::rename)
                .delete(devices::forget),
        )
        .route("/admin/clipboard", get(clipboard::grants))
        .route(
            "/admin/clipboard/{kind}/{id}",
            post(clipboard::grant).delete(clipboard::revoke),
        )
        .route("/admin/code", post(registry::issue))
        .route("/admin/viewer-code", post(viewers::issue))
        .route("/admin/viewer-qr", post(viewers::issue_qr))
        .route("/admin/viewers", get(viewers::list))
        .route(
            "/admin/viewers/{id}",
            axum::routing::delete(viewers::revoke),
        )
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
    let mode = match args.first().map(String::as_str) {
        Some("check") if args.len() == 1 => tls::Mode::Check,
        Some("reissue") if args.len() == 1 => tls::Mode::Reissue,
        None => tls::Mode::Serve,
        _ => return cli::admin(&args).await,
    };
    let owner = localhub_core::token()?;
    let addr = localhub_core::address()?;
    let lan = env_lan()?;
    if lan.is_some_and(|a| std::net::SocketAddr::V4(a) == addr) {
        return Err("LAN and loopback listeners must be distinct".into());
    }
    let advertise = if localhub_core::discovery::enabled()? {
        if !lan.is_some_and(|a| a.ip().is_private()) {
            return Err("discovery requires a private LOCALHUB_LAN_ADDR".into());
        }
        Some(
            std::env::var("LOCALHUB_LAN_HOST")
                .ok()
                .and_then(|host| localhub_core::discovery::dns_name(&host))
                .ok_or("discovery requires a .local LOCALHUB_LAN_HOST in the TLS identity")?,
        )
    } else {
        None
    };
    let dir = localhub_core::private_dir("hub")?;
    let lock = std::fs::File::open(&dir)?;
    if mode != tls::Mode::Check {
        lock.try_lock().map_err(|_| "hub state already in use")?;
    }
    history::History::validate_config()?;
    let registry = registry::Registry::load(dir.join("devices.json"))?;
    let viewers = viewers::Viewers::load(dir.join("viewers.json"))?;
    let clipboard =
        clipboard::Clipboard::load(dir.join("clipboard.json"), |peer| match peer.kind {
            localhub_core::clipboard::Kind::Agent => registry.tokens.get(&peer.id).cloned(),
            localhub_core::clipboard::Kind::Viewer => {
                viewers.credential_hash(peer.id).map(str::to_owned)
            }
        })?;
    let transport = if let Some(bind) = lan {
        Some((bind, tls::configure(&dir, bind, mode).await?))
    } else {
        if mode == tls::Mode::Reissue || std::env::var_os("LOCALHUB_LAN_HOST").is_some() {
            return Err("set LOCALHUB_LAN_ADDR first".into());
        }
        None
    };
    if mode != tls::Mode::Serve {
        println!("Hub configuration valid");
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let (history, mut records) = history::History::start(dir.join("history.sqlite3")).await?;
    devices::reconcile(&mut records, registry.tokens.keys().copied());
    for (&id, record) in &records {
        history.queue_device(id, record.clone());
    }
    let db = Arc::new(RwLock::new(Database {
        lan,
        history: history.clone(),
        tls_dates: transport.as_ref().map(|(_, (_, dates))| *dates),
        entries: BTreeMap::new(),
        records,
        events: events::Events::default(),
        registry,
        viewers,
        clipboard,
    }));
    let router = app(owner, db.clone());
    eprintln!("Listening on {}", listener.local_addr()?);
    let (draining, mut local_draining) = tokio::sync::watch::channel(false);
    let mut lan_draining = draining.subscribe();
    let streams = db.read().await.events.closing();
    let lan_handle = axum_server::Handle::new();
    let lan_shutdown = lan_handle.clone();
    let local = axum::serve(listener, router).with_graceful_shutdown(async move {
        let _ = local_draining.wait_for(|stopping| *stopping).await;
    });
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let shutdown = async {
        tokio::select! {_=terminate.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
    };
    let advertisement = Arc::new(tokio::sync::Mutex::new(None));
    let publish = advertisement.clone();
    let serve = async move {
        if let Some((addr, (config, _))) = transport {
            tokio::spawn(clipboard::cleanup(db.clone()));
            let lan = Router::new()
                .route("/health", get(|| async { "ok" }))
                .route("/api/v1/metrics", post(remote))
                .route("/api/v1/identity/{id}", axum::routing::head(identity))
                .route("/api/v1/pair", post(registry::pair))
                .nest("/mobile/v1", viewers::routes())
                .nest("/viewer/v1", viewers::routes())
                .layer(DefaultBodyLimit::max(16384))
                .merge(clipboard::routes())
                .layer(middleware::from_fn_with_state(db.clone(), limit_lan))
                .with_state(db);
            let server = async move {
                let mut delay = 1;
                let socket = loop {
                    match tokio::net::TcpListener::bind(addr).await {
                        Ok(socket) => break socket,
                        Err(err) if err.kind() == std::io::ErrorKind::AddrNotAvailable => {
                            if delay == 1 {
                                eprintln!(
                                    "Waiting for LAN address {addr}. Owner API remains available"
                                );
                            }
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_secs(delay)) => (),
                                _ = lan_draining.wait_for(|stopping| *stopping) => return Ok(()),
                            }
                            delay = (delay * 2).min(30)
                        }
                        Err(err) => return Err(err),
                    }
                };
                if let Some(host) = advertise {
                    match localhub_core::discovery::Advertisement::publish(addr, &host) {
                        Ok(service) => *publish.lock().await = Some(service),
                        Err(_) => {
                            eprintln!("LAN discovery unavailable. Manual HTTPS remains available.")
                        }
                    }
                }
                eprintln!("TLS listening on {addr}");
                axum_server::from_tcp_rustls(socket.into_std()?, config)?
                    .handle(lan_handle)
                    .serve(lan.into_make_service_with_connect_info::<std::net::SocketAddr>())
                    .await
            };
            tokio::try_join!(async { local.await }, server)?;
        } else {
            local.await?;
        }
        Ok::<(), Error>(())
    };
    tokio::pin!(serve);
    let result = tokio::select! {
        result = &mut serve => result,
        _ = shutdown => {
            streams.send_replace(true);
            draining.send_replace(true);
            lan_shutdown.graceful_shutdown(Some(Duration::from_secs(1)));
            tokio::time::timeout(Duration::from_secs(2), &mut serve).await.unwrap_or_else(|_| {
                eprintln!("Stopped serving after HTTP drain deadline");
                Ok(())
            })
        }
    };
    if let Some(service) = advertisement.lock().await.take() {
        service.withdraw().await;
    }
    history.shutdown().await;
    result
}
fn env_lan() -> Result<Option<std::net::SocketAddrV4>, Error> {
    match std::env::var("LOCALHUB_LAN_ADDR") {
        Ok(v) => Ok(Some(v.parse()?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn heartbeat(headers: &HeaderMap) -> Option<Duration> {
    if headers.get_all("x-localhub-interval").iter().count() > 1 {
        return None;
    }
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
        let received = boottime();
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
