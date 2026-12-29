use super::{Device, Store};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use localhub_core::{Error, atomic_write, boottime, fingerprint, private_read};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub struct Registry {
    path: PathBuf,
    pub tokens: BTreeMap<Uuid, String>,
    codes: Vec<(String, Duration)>,
    pub pairing: Budget,
    pub owner: Budget,
    agents: BTreeMap<std::net::IpAddr, Budget>,
}
pub struct Budget {
    start: Instant,
    used: u32,
}
impl Default for Budget {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            used: 0,
        }
    }
}
impl Budget {
    pub fn allow(&mut self, limit: u32) -> bool {
        if self.start.elapsed() >= Duration::from_secs(60) {
            *self = Self::default()
        }
        if self.used >= limit {
            return false;
        }
        self.used += 1;
        true
    }
}
pub(super) fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
impl Registry {
    pub fn allow_peer(&mut self, ip: std::net::IpAddr) -> bool {
        if self.agents.len() >= 512 && !self.agents.contains_key(&ip) {
            self.agents
                .retain(|_, b| b.start.elapsed() < Duration::from_secs(60));
            if self.agents.len() >= 512 {
                return false;
            }
        }
        self.agents.entry(ip).or_default().allow(180)
    }
    pub fn load(path: PathBuf) -> Result<Self, Error> {
        let tokens = if path.try_exists()? {
            serde_json::from_slice(&private_read(&path)?).map_err(|_| "invalid device registry")?
        } else {
            BTreeMap::new()
        };
        if tokens.len() > 256
            || tokens.iter().any(|(id, h): (&Uuid, &String)| {
                id.is_nil() || h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err("invalid device registry".into());
        }
        Ok(Self {
            path,
            tokens,
            codes: vec![],
            pairing: Budget::default(),
            owner: Budget::default(),
            agents: BTreeMap::new(),
        })
    }
    fn save(&mut self, next: BTreeMap<Uuid, String>) -> Result<(), StatusCode> {
        let bytes = serde_json::to_vec(&next).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        atomic_write(&self.path, &bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        self.tokens = next;
        Ok(())
    }
    fn issue(&mut self) -> Result<String, StatusCode> {
        self.codes.retain(|(_, end)| *end > boottime());
        if self.codes.len() >= 16 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let code = secret();
        self.codes.push((
            fingerprint(code.as_bytes()),
            boottime() + Duration::from_secs(300),
        ));
        Ok(code)
    }
    fn consume(&mut self, code: &str, now: Duration) -> bool {
        let hash = fingerprint(code.as_bytes());
        let Some(index) = self
            .codes
            .iter()
            .position(|(h, end)| *end > now && bool::from(h.as_bytes().ct_eq(hash.as_bytes())))
        else {
            return false;
        };
        self.codes.swap_remove(index);
        true
    }
}
pub async fn issue(State(db): State<Store>) -> Result<String, StatusCode> {
    db.write().await.registry.issue()
}
pub async fn list(State(db): State<Store>) -> Json<Vec<Device>> {
    let db = db.read().await;
    let now = boottime();
    Json(
        db.registry
            .tokens
            .keys()
            .map(|id| db.view(*id, now))
            .collect(),
    )
}
pub async fn revoke(
    State(db): State<Store>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, StatusCode> {
    let mut db = db.write().await;
    let mut next = db.registry.tokens.clone();
    next.remove(&id).ok_or(StatusCode::NOT_FOUND)?;
    db.registry.save(next)?;
    db.entries.remove(&id);
    let mut record = db.records.remove(&id).unwrap_or_else(|| {
        super::devices::Record::new(super::devices::Kind::Paired, localhub_core::now_ms())
    });
    record.retire();
    db.update_record(id, record.clone());
    // The credential change is already durable in the rollback-compatible store.
    // Retain the queued SQLite update if storage is temporarily unavailable.
    let _ = db.history.edit_device(id, Some(record)).await;
    db.events.publish(crate::events::Change::OwnerRegistry(id));
    db.clipboard.remove_peer(localhub_core::clipboard::Peer {
        kind: localhub_core::clipboard::Kind::Agent,
        id,
    });
    Ok(StatusCode::NO_CONTENT)
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    device_id: Uuid,
    code: String,
}
pub async fn pair(
    State(db): State<Store>,
    Json(Pair { device_id, code }): Json<Pair>,
) -> Result<String, StatusCode> {
    let mut db = db.write().await;
    if !db.registry.pairing.allow(20) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    if !db.registry.consume(&code, boottime()) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if device_id.is_nil()
        || db.entries.contains_key(&device_id)
        || db.registry.tokens.contains_key(&device_id)
    {
        return Err(StatusCode::CONFLICT);
    }
    if db.len() >= 256 {
        return Err(StatusCode::INSUFFICIENT_STORAGE);
    }
    let token = secret();
    let mut next = db.registry.tokens.clone();
    next.insert(device_id, fingerprint(token.as_bytes()));
    db.registry.save(next)?;
    let mut record = db.records.remove(&device_id).unwrap_or_else(|| {
        super::devices::Record::new(super::devices::Kind::Paired, localhub_core::now_ms())
    });
    record.kind = super::devices::Kind::Paired;
    db.update_record(device_id, record.clone());
    // The credential change is already durable in the rollback-compatible store.
    // Retain the queued SQLite update if storage is temporarily unavailable.
    let _ = db.history.edit_device(device_id, Some(record)).await;
    db.events.publish(crate::events::Change::Device(device_id));
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expiration_and_replay() {
        let mut registry = Registry::load(std::env::temp_dir().join(secret())).unwrap();
        let code = registry.issue().unwrap();
        assert!(!registry.consume("invalid", boottime()));
        assert!(registry.consume(&code, boottime()));
        assert!(!registry.consume(&code, boottime()));
        let code = registry.issue().unwrap();
        assert!(!registry.consume(&code, boottime() + Duration::from_secs(301)));
    }
}
