use super::{
    Device, Store, bearer,
    history::{Point, Range},
    registry::{Budget, secret},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use localhub_core::{
    Error, atomic_write, boottime, fingerprint, now_ms, private_dir, private_read,
    viewer_qr::{LIFETIME_SECS, Pairing},
};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const CODE_TTL: Duration = Duration::from_secs(LIFETIME_SECS);
const MAX_VIEWERS: usize = 64;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Viewer {
    label: String,
    paired_at_ms: u64,
    hash: String,
}

#[derive(serde::Serialize)]
pub struct Listing {
    id: Uuid,
    label: String,
    paired_at_ms: u64,
}

pub struct Viewers {
    path: PathBuf,
    viewers: BTreeMap<Uuid, Viewer>,
    codes: Vec<(String, Duration)>,
    pairing: Budget,
}

fn label_valid(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 80 && !label.contains(char::is_control)
}

impl Viewers {
    pub fn load(path: PathBuf) -> Result<Self, Error> {
        let viewers: BTreeMap<Uuid, Viewer> = if path.try_exists()? {
            serde_json::from_slice(&private_read(&path)?).map_err(|_| "invalid viewer registry")?
        } else {
            BTreeMap::new()
        };
        if viewers.len() > MAX_VIEWERS
            || viewers.iter().any(|(id, viewer)| {
                id.is_nil()
                    || !label_valid(&viewer.label)
                    || viewer.hash.len() != 64
                    || !viewer.hash.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err("invalid viewer registry".into());
        }
        Ok(Self {
            path,
            viewers,
            codes: Vec::new(),
            pairing: Budget::default(),
        })
    }

    fn save(&mut self, next: BTreeMap<Uuid, Viewer>) -> Result<(), StatusCode> {
        let bytes = serde_json::to_vec(&next).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        atomic_write(&self.path, &bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        self.viewers = next;
        Ok(())
    }

    fn issue(&mut self, now: Duration) -> Result<String, StatusCode> {
        self.codes.retain(|(_, end)| *end > now);
        if self.codes.len() >= 16 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let code = format!("lhvc_{}", secret());
        self.codes
            .push((fingerprint(code.as_bytes()), now + CODE_TTL));
        Ok(code)
    }

    fn pair(&mut self, code: &str, label: String, now: Duration) -> Result<String, StatusCode> {
        if !self.pairing.allow(20) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        if !label_valid(&label) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let hash = fingerprint(code.as_bytes());
        let index = self
            .codes
            .iter()
            .position(|(h, end)| *end > now && bool::from(h.as_bytes().ct_eq(hash.as_bytes())))
            .ok_or(StatusCode::UNAUTHORIZED)?;
        if self.viewers.len() >= MAX_VIEWERS {
            return Err(StatusCode::INSUFFICIENT_STORAGE);
        }
        let id = Uuid::new_v4();
        let token = format!("lhv_{}_{}", id.simple(), secret());
        let mut next = self.viewers.clone();
        next.insert(
            id,
            Viewer {
                label,
                paired_at_ms: now_ms(),
                hash: fingerprint(token.as_bytes()),
            },
        );
        self.save(next)?;
        self.codes.swap_remove(index);
        Ok(token)
    }

    pub fn token_id(&self, token: &[u8]) -> Option<Uuid> {
        if token.len() != 101 {
            return None;
        }
        let rest = token
            .strip_prefix(b"lhv_")
            .filter(|rest| rest[32] == b'_')?;
        let id = Uuid::try_parse_ascii(&rest[..32]).ok()?;
        let expected = self.credential_hash(id)?;
        bool::from(expected.as_bytes().ct_eq(fingerprint(token).as_bytes())).then_some(id)
    }

    pub fn authorized(&self, headers: &HeaderMap) -> bool {
        bearer(headers)
            .and_then(|token| self.token_id(token))
            .is_some()
    }

    pub fn credential_hash(&self, id: Uuid) -> Option<&str> {
        self.viewers.get(&id).map(|viewer| viewer.hash.as_str())
    }

    pub fn label(&self, id: Uuid) -> Option<&str> {
        self.viewers.get(&id).map(|viewer| viewer.label.as_str())
    }
}

pub fn routes() -> Router<Store> {
    use axum::routing::{get, head, post};
    Router::new()
        .route("/devices", get(devices))
        .route("/registry", get(inventory))
        .route("/devices/{id}", get(device))
        .route("/devices/{id}/history", get(history))
        .route("/pair", post(pair))
        .route("/session", head(session))
        .route("/events", get(crate::events::viewer))
}

pub async fn session(State(db): State<Store>, headers: HeaderMap) -> StatusCode {
    if db.read().await.viewers.authorized(&headers) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

#[derive(serde::Serialize)]
pub struct Overview {
    device_id: Uuid,
    last_seen_ms: Option<u64>,
    online: bool,
    hostname: Option<String>,
    cpu_percent: Option<f64>,
    ram: Option<localhub_core::Capacity>,
    gpu_percent: Option<u8>,
    vram_used_bytes: Option<u64>,
    vram_total_bytes: Option<u64>,
    temperature_c: Option<f64>,
    battery_percent: Option<u8>,
    rx_bps: Option<u64>,
    tx_bps: Option<u64>,
}

impl Overview {
    pub(super) fn from_snapshot(
        device_id: Uuid,
        entry: Option<&super::Entry>,
        now: Duration,
    ) -> Self {
        let s = entry.map(|e| &e.snapshot);
        let a = s.and_then(|s| s.advanced.as_ref());
        let gpu = a.and_then(|a| a.graphics.as_ref()).and_then(|g| g.first());
        let nvidia = s.and_then(|s| s.nvidia.as_ref()).and_then(|g| g.first());
        let battery = a.and_then(|a| a.batteries.as_ref()).and_then(|b| b.first());
        let interfaces = a.and_then(|a| a.interfaces.as_deref()).unwrap_or_default();
        let total = |rate: fn(&localhub_core::Interface) -> Option<u64>| {
            interfaces
                .iter()
                .filter_map(rate)
                .reduce(u64::saturating_add)
        };
        Self {
            device_id,
            last_seen_ms: entry.map(|e| e.last_seen_ms),
            online: entry.is_some_and(|e| now.saturating_sub(e.received) < e.timeout),
            hostname: s.and_then(|s| s.hostname.clone()),
            cpu_percent: s.and_then(|s| s.cpu_percent),
            ram: s.and_then(|s| s.ram.clone()),
            gpu_percent: gpu
                .and_then(|g| g.percent)
                .or_else(|| nvidia.and_then(|g| g.utilization_percent)),
            vram_used_bytes: gpu
                .and_then(|g| g.used_bytes)
                .or_else(|| nvidia.and_then(|g| g.vram_used_bytes)),
            vram_total_bytes: gpu
                .and_then(|g| g.total_bytes)
                .or_else(|| nvidia.and_then(|g| g.vram_total_bytes)),
            temperature_c: a
                .and_then(|a| a.temperatures.as_ref())
                .into_iter()
                .flatten()
                .map(|sensor| sensor.celsius)
                .chain(gpu.and_then(|g| g.celsius))
                .chain(nvidia.and_then(|g| g.temperature_c).map(f64::from))
                .reduce(f64::max),
            battery_percent: battery.and_then(|b| b.percent),
            rx_bps: total(|i| i.rx_bps),
            tx_bps: total(|i| i.tx_bps),
        }
    }
}

async fn inventory(
    State(db): State<Store>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    let db = db.read().await;
    if !db.viewers.authorized(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let now = boottime();
    let items: Vec<_> = db
        .ids()
        .into_iter()
        .map(|id| db.public_inventory_item(id, now))
        .collect();
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(items)))
}

pub async fn devices(
    State(db): State<Store>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    let db = db.read().await;
    if !db.viewers.authorized(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let now = boottime();
    let devices: Vec<_> = db
        .ids()
        .into_iter()
        .map(|id| Overview::from_snapshot(id, db.entries.get(&id), now))
        .collect();
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(devices)))
}

pub async fn device(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    let db = db.read().await;
    if !db.viewers.authorized(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let device: Device = db
        .ids()
        .contains(&id)
        .then(|| db.view(id, boottime()))
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(device)))
}

pub async fn history(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Query(range): Query<Range>,
) -> Result<impl IntoResponse, StatusCode> {
    let history = {
        let db = db.read().await;
        if !db.viewers.authorized(&headers) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if !db.ids().contains(&id) {
            return Err(StatusCode::NOT_FOUND);
        }
        db.history.clone()
    };
    let points: Json<Vec<Point>> = history.points(id, range).await?;
    let db = db.read().await;
    if !db.viewers.authorized(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !db.ids().contains(&id) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], points))
}

pub async fn issue(State(db): State<Store>) -> Result<impl IntoResponse, StatusCode> {
    let mut db = db.write().await;
    if db.lan.is_none() {
        return Err(StatusCode::CONFLICT);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        db.viewers.issue(boottime())?,
    ))
}

pub async fn issue_qr(State(db): State<Store>) -> Result<impl IntoResponse, StatusCode> {
    let mut db = db.write().await;
    let address = db
        .lan
        .filter(|addr| addr.ip().is_private())
        .ok_or(StatusCode::CONFLICT)?;
    let ca = private_dir("hub")
        .and_then(|dir| private_read(&dir.join("ca.der")))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let now = now_ms();
    let pairing = Pairing {
        address,
        expires_at_ms: now + LIFETIME_SECS * 1000,
        code: db.viewers.issue(boottime())?,
        ca,
    };
    let text = pairing
        .encode(now)
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], text))
}

pub async fn list(State(db): State<Store>) -> Json<Vec<Listing>> {
    Json(
        db.read()
            .await
            .viewers
            .viewers
            .iter()
            .map(|(id, v)| Listing {
                id: *id,
                label: v.label.clone(),
                paired_at_ms: v.paired_at_ms,
            })
            .collect(),
    )
}

pub async fn revoke(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, StatusCode> {
    let mut db = db.write().await;
    let mut next = db.viewers.viewers.clone();
    next.remove(&id).ok_or(StatusCode::NOT_FOUND)?;
    db.viewers.save(next)?;
    db.clipboard.remove_peer(localhub_core::clipboard::Peer {
        kind: localhub_core::clipboard::Kind::Viewer,
        id,
    });
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    code: String,
    label: String,
}

pub async fn pair(
    State(db): State<Store>,
    Json(Pair { code, label }): Json<Pair>,
) -> Result<impl IntoResponse, StatusCode> {
    let token = db.write().await.viewers.pair(&code, label, boottime())?;
    Ok(([(header::CACHE_CONTROL, "no-store")], token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiring_single_use_codes_and_persisted_token() {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let mut registry = Viewers::load(path.clone()).unwrap();
        let now = boottime();
        let expired = registry.issue(now).unwrap();
        assert_eq!(
            registry.pair(&expired, "Test".into(), now + CODE_TTL),
            Err(StatusCode::UNAUTHORIZED)
        );
        let code = registry.issue(now).unwrap();
        let token = registry.pair(&code, "Test".into(), now).unwrap();
        assert_eq!(
            registry.pair(&code, "Test".into(), now),
            Err(StatusCode::UNAUTHORIZED)
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        assert!(registry.authorized(&headers));
        assert!(Viewers::load(path.clone()).unwrap().authorized(&headers));
        registry.save(BTreeMap::new()).unwrap();
        assert!(!registry.authorized(&headers));
        std::fs::remove_file(path).unwrap();
    }
}
