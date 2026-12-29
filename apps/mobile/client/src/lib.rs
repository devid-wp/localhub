//! The monitor's fixed LAN HTTPS operations. Credentials never appear in URLs or errors.
use localhub_core::{
    fingerprint, now_ms,
    viewer_qr::{Invalid, Pairing},
};
use reqwest::{
    Certificate, Client, RequestBuilder, Response, StatusCode, Url,
    dns::{Addrs, Name, Resolve, Resolving},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{net::IpAddr, sync::Arc, time::Duration};
use uuid::Uuid;

const CA_LIMIT: usize = 16 * 1024;
const TOKEN_SIZE: usize = 101;
pub const HISTORY_LIMIT: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Address,
    Fingerprint,
    Certificate,
    PairingCode,
    PairingRejected,
    Unauthorized,
    NotFound,
    Busy,
    Unreachable,
    InvalidResponse,
    Storage,
    Cancelled,
    AlreadyPaired,
    InvalidQr,
    QrExpired,
    QrFingerprint,
    CameraDenied,
    CameraUnavailable,
    ScanTimedOut,
}

type Result<T> = std::result::Result<T, Failure>;

fn private(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if ip.is_private() || ip.is_loopback())
}

struct LanResolver;
impl Resolve for LanResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str().to_owned(), 0)).await?;
            Ok(Box::new(addresses.filter(|address| private(address.ip()))) as Addrs)
        })
    }
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|b| b.is_ascii_hexdigit())
}

struct Hub {
    origin: String,
    client: Client,
}
impl Hub {
    fn new(origin: &str, ca: &[u8]) -> Result<Self> {
        let origin = origin.trim().trim_end_matches('/');
        let url = Url::parse(origin).map_err(|_| Failure::Address)?;
        // Compare with the parsed origin to reject any path, userinfo, query or fragment.
        if url.scheme() != "https"
            || url.origin().ascii_serialization() != origin
            || url.port() == Some(0)
        {
            return Err(Failure::Address);
        }
        let host = url.host_str().ok_or(Failure::Address)?;
        if host.starts_with('[') || host.parse::<IpAddr>().is_ok_and(|ip| !private(ip)) {
            return Err(Failure::Address);
        }
        if ca.is_empty() || ca.len() > CA_LIMIT {
            return Err(Failure::Certificate);
        }
        let client = Client::builder()
            .https_only(true)
            .tls_built_in_root_certs(false)
            .add_root_certificate(Certificate::from_der(ca).map_err(|_| Failure::Certificate)?)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(LanResolver))
            .timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(1)
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| Failure::Certificate)?;
        Ok(Self {
            origin: origin.into(),
            client,
        })
    }

    fn url(&self, resource: &str) -> String {
        format!("{}{}", self.origin, resource)
    }
}

async fn send(request: RequestBuilder) -> Result<Response> {
    let response = request.send().await.map_err(|_| Failure::Unreachable)?;
    match response.status() {
        status if status.is_success() => Ok(response),
        StatusCode::UNAUTHORIZED => Err(Failure::Unauthorized),
        StatusCode::NOT_FOUND => Err(Failure::NotFound),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => Err(Failure::Busy),
        _ => Err(Failure::InvalidResponse),
    }
}

async fn limited(mut response: Response, max: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(Failure::InvalidResponse);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Unreachable)? {
        if chunk.len() > max - body.len() {
            return Err(Failure::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub struct VerifiedHub {
    hub: Hub,
    ca: Vec<u8>,
}
impl VerifiedHub {
    pub async fn connect(origin: &str, ca: Vec<u8>, expected: &str) -> Result<Self> {
        let expected = expected.trim();
        if !hex(expected, 64) || !fingerprint(&ca).eq_ignore_ascii_case(expected) {
            return Err(Failure::Fingerprint);
        }
        let hub = Hub::new(origin, &ca)?;
        send(hub.client.head(hub.url("/health"))).await?;
        Ok(Self { hub, ca })
    }

    pub async fn pair(self, label: &str, code: &str) -> Result<Monitor> {
        let code = code.trim();
        if !code.strip_prefix("lhvc_").is_some_and(|s| hex(s, 64)) {
            return Err(Failure::PairingCode);
        }
        let label = label.trim();
        if label.is_empty() || label.len() > 80 || label.contains(char::is_control) {
            return Err(Failure::PairingRejected);
        }
        let response = send(
            self.hub
                .client
                .post(self.hub.url("/mobile/v1/pair"))
                .json(&json!({ "label": label, "code": code })),
        )
        .await
        .map_err(|error| match error {
            Failure::Unauthorized | Failure::NotFound => Failure::PairingRejected,
            other => other,
        })?;
        let token = String::from_utf8(limited(response, TOKEN_SIZE).await?)
            .map_err(|_| Failure::InvalidResponse)?;
        if !valid_token(&token) {
            return Err(Failure::InvalidResponse);
        }
        Ok(Monitor {
            hub: self.hub,
            ca: self.ca,
            token,
        })
    }
}

pub struct ScannedPairing {
    pairing: Pairing,
    hub: Hub,
}

fn qr_error(error: Invalid) -> Failure {
    match error {
        Invalid::Format => Failure::InvalidQr,
        Invalid::Address => Failure::Address,
        Invalid::Expiry => Failure::QrExpired,
        Invalid::Fingerprint => Failure::QrFingerprint,
    }
}

impl ScannedPairing {
    // Only parses and builds a TLS client. No network activity occurs before confirmation.
    pub fn parse(text: &str) -> Result<Self> {
        let pairing = Pairing::decode(text, now_ms()).map_err(qr_error)?;
        let hub = Hub::new(&pairing.origin(), &pairing.ca)?;
        Ok(Self { pairing, hub })
    }

    pub fn origin(&self) -> &str {
        &self.hub.origin
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.pairing.ca)
    }

    pub async fn enroll(self, label: &str) -> Result<Monitor> {
        self.pairing.validate(now_ms()).map_err(qr_error)?;
        send(self.hub.client.head(self.hub.url("/health"))).await?;
        self.pairing.validate(now_ms()).map_err(qr_error)?;
        let verified = VerifiedHub {
            hub: self.hub,
            ca: self.pairing.ca,
        };
        verified.pair(label, &self.pairing.code).await
    }
}

fn valid_token(token: &str) -> bool {
    token
        .strip_prefix("lhv_")
        .and_then(|rest| rest.split_once('_'))
        .is_some_and(|(id, secret)| hex(id, 32) && hex(secret, 64))
}

#[derive(Serialize, Deserialize)]
struct Stored {
    origin: String,
    ca: Vec<u8>,
    token: String,
}

pub struct Monitor {
    hub: Hub,
    ca: Vec<u8>,
    token: String,
}
impl Monitor {
    // Called only by the platform credential store.
    pub fn restore(payload: &str) -> Result<Self> {
        if payload.len() > 80 * 1024 {
            return Err(Failure::Storage);
        }
        let value: Stored = serde_json::from_str(payload).map_err(|_| Failure::Storage)?;
        if !valid_token(&value.token) {
            return Err(Failure::Storage);
        }
        let hub = Hub::new(&value.origin, &value.ca).map_err(|_| Failure::Storage)?;
        Ok(Self {
            hub,
            ca: value.ca,
            token: value.token,
        })
    }

    pub fn credential_payload(&self) -> Result<String> {
        serde_json::to_string(&Stored {
            origin: self.hub.origin.clone(),
            ca: self.ca.clone(),
            token: self.token.clone(),
        })
        .map_err(|_| Failure::Storage)
    }

    pub fn origin(&self) -> &str {
        &self.hub.origin
    }

    pub fn clipboard(&self) -> localhub_core::clipboard_client::Client<'_> {
        localhub_core::clipboard_client::Client {
            client: &self.hub.client,
            origin: self.origin(),
            token: &self.token,
            agent: None,
        }
    }

    pub async fn relocate(&self, origin: &str) -> Result<Self> {
        let hub = Hub::new(origin, &self.ca)?;
        send(
            hub.client
                .head(hub.url("/mobile/v1/session"))
                .bearer_auth(&self.token),
        )
        .await?;
        Ok(Self {
            hub,
            ca: self.ca.clone(),
            token: self.token.clone(),
        })
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, max: usize) -> Result<T> {
        let response = send(
            self.hub
                .client
                .get(self.hub.url(path))
                .bearer_auth(&self.token),
        )
        .await?;
        serde_json::from_slice(&limited(response, max).await?).map_err(|_| Failure::InvalidResponse)
    }

    pub async fn devices(&self) -> Result<Vec<Value>> {
        let rows: Vec<Value> = self.get("/mobile/v1/devices", 512 * 1024).await?;
        if rows.len() > 256 {
            return Err(Failure::InvalidResponse);
        }
        Ok(rows)
    }

    pub async fn device(&self, id: Uuid) -> Result<Value> {
        self.get(&format!("/mobile/v1/devices/{id}"), 32 * 1024)
            .await
    }

    pub async fn history(&self, id: Uuid) -> Result<Vec<Value>> {
        let rows: Vec<Value> = self
            .get(
                &format!("/mobile/v1/devices/{id}/history?limit={HISTORY_LIMIT}"),
                256 * 1024,
            )
            .await?;
        if rows.len() > HISTORY_LIMIT {
            return Err(Failure::InvalidResponse);
        }
        Ok(rows)
    }
}
