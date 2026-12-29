use super::{
    Store, bearer,
    registry::{Budget, secret},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use localhub_core::{Error, atomic_write, boottime, fingerprint, now_ms, private_read};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const CODE_TTL: Duration = Duration::from_secs(300);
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

    pub fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(token) = bearer(headers).filter(|t| t.len() == 101) else {
            return false;
        };
        let Some(id) = token
            .strip_prefix(b"lhv_")
            .filter(|rest| rest[32] == b'_')
            .and_then(|rest| Uuid::try_parse_ascii(&rest[..32]).ok())
        else {
            return false;
        };
        self.viewers
            .get(&id)
            .is_some_and(|v| bool::from(v.hash.as_bytes().ct_eq(fingerprint(token).as_bytes())))
    }
}

pub async fn session(State(db): State<Store>, headers: HeaderMap) -> StatusCode {
    if db.read().await.viewers.authorized(&headers) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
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
