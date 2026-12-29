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
    snapshot: Snapshot,
    last_seen_ms: u64,
    online: bool,
}
impl Entry {
    fn view(&self, now: Instant) -> Device {
        Device {
            snapshot: self.snapshot.clone(),
            last_seen_ms: self.last_seen_ms,
            online: now.duration_since(self.received) < self.timeout,
        }
    }
}
type Store = Arc<RwLock<BTreeMap<Uuid, Entry>>>;
async fn submit(
    State(db): State<Store>,
    headers: HeaderMap,
    Json(snapshot): Json<Snapshot>,
) -> StatusCode {
    let Some(timeout) = heartbeat(&headers) else {
        return StatusCode::BAD_REQUEST;
    };
    if !snapshot.valid() || now_ms().saturating_sub(snapshot.sampled_at_ms) > 60000 {
        return StatusCode::UNPROCESSABLE_ENTITY;
    }
    let mut db = db.write().await;
    if db.len() >= 256 && !db.contains_key(&snapshot.device_id) {
        return StatusCode::INSUFFICIENT_STORAGE;
    }
    db.insert(
        snapshot.device_id,
        Entry {
            snapshot,
            last_seen_ms: now_ms(),
            received: Instant::now(),
            timeout,
        },
    );
    StatusCode::NO_CONTENT
}
async fn devices(State(db): State<Store>) -> Json<Vec<Device>> {
    let db = db.read().await;
    let now = Instant::now();
    Json(db.values().map(|e| e.view(now)).collect())
}
async fn device(State(db): State<Store>, Path(id): Path<Uuid>) -> Result<Json<Device>, StatusCode> {
    db.read()
        .await
        .get(&id)
        .map(|e| Json(e.view(Instant::now())))
        .ok_or(StatusCode::NOT_FOUND)
}
async fn authorize(
    State(token): State<Arc<String>>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let mut headers = req.headers().get_all(AUTHORIZATION).iter();
    let supplied = headers
        .next()
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if headers.next().is_some() || !bool::from(token.as_bytes().ct_eq(supplied)) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(req).await)
}
fn app(token: String) -> Router {
    Router::new()
        .route("/api/v1/metrics", post(submit))
        .route("/api/v1/devices", get(devices))
        .route("/api/v1/devices/{id}", get(device))
        .layer(DefaultBodyLimit::max(16384))
        .route_layer(middleware::from_fn_with_state(Arc::new(token), authorize))
        .route("/health", get(|| async { "ok" }))
        .with_state(Store::default())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let dir = localhub_core::private_dir("hub")?;
    let lock = std::fs::File::open(&dir)?;
    lock.try_lock().map_err(|_| "hub state already in use")?;
    let router = app(localhub_core::token()?);
    let listener = tokio::net::TcpListener::bind(localhub_core::address()?).await?;
    eprintln!("Listening on {}", listener.local_addr()?);
    let local = axum::serve(listener, router);
    if let Some(s) = std::env::var_os("LOCALHUB_LAN_ADDR") {
        let addr = s.to_str().ok_or("invalid LAN address")?.parse()?;
        let config = tls::configure(&dir, addr).await?;
        let lan = Router::new().route("/health", get(|| async { "ok" }));
        let server = axum_server::bind_rustls(std::net::SocketAddr::V4(addr), config)
            .serve(lan.into_make_service());
        tokio::select! {r=local=>r?,r=server=>r?}
    } else {
        local.await?;
    }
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
            },
        };
        assert!(entry.view(received + Duration::from_secs(9)).online);
        assert!(!entry.view(received + Duration::from_secs(10)).online);
    }
}
