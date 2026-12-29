//! Fixed clipboard API operations over an existing pinned LAN HTTPS transport.
use crate::clipboard::{AGENT_ID_HEADER, MAX_TEXT, Peer, State, WINDOW_HEADER};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Unauthorized,
    Disabled,
    Unavailable,
    Stale,
    Busy,
    TextSize,
    Network,
    Invalid,
    Foreground,
    LocalClipboard,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => "Pairing is missing or revoked",
            Self::Disabled => "The owner has not enabled clipboard access for this device",
            Self::Unavailable => {
                "The recipient or transfer is unavailable, expired, or already handled"
            }
            Self::Stale => "The send window or request is stale. Refresh before trying again",
            Self::Busy => "Clipboard queue or rate limit reached. Try again shortly",
            Self::TextSize => "Clipboard transfer requires 1–65536 bytes of UTF-8 text",
            Self::Network => "Could not reach the hub over verified HTTPS",
            Self::Invalid => "Unexpected clipboard protocol response",
            Self::Foreground => "Keep LocalHub in the foreground to use the clipboard",
            Self::LocalClipboard => "Could not access plain text in the local clipboard",
        })
    }
}
impl std::error::Error for Failure {}

#[derive(Serialize)]
pub struct Preview {
    pub text: String,
    pub remaining_ms: u64,
}

type Result<T> = std::result::Result<T, Failure>;

pub struct Client<'a> {
    pub client: &'a reqwest::Client,
    pub origin: &'a str,
    pub token: &'a str,
    pub agent: Option<Uuid>,
}
impl Client<'_> {
    fn request(&self, method: Method, resource: &str) -> RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}/clipboard/v1/{resource}", self.origin))
            .bearer_auth(self.token);
        match self.agent {
            Some(id) => request.header(AGENT_ID_HEADER, id.to_string()),
            None => request,
        }
    }

    pub async fn state(&self) -> Result<State> {
        json(self.request(Method::GET, "state"), 256 * 1024).await
    }

    pub async fn send(&self, to: Peer, window: &str, text: String) -> Result<Uuid> {
        if text.is_empty() || text.len() > MAX_TEXT {
            return Err(Failure::TextSize);
        }
        json(
            self.request(
                Method::POST,
                &format!("outbox/{}/{}/{}", to.kind.as_str(), to.id, Uuid::new_v4()),
            )
            .header(WINDOW_HEADER, window)
            .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(text),
            64,
        )
        .await
    }

    pub async fn preview(&self, id: Uuid) -> Result<Preview> {
        let response = send(self.request(Method::GET, &format!("inbox/{id}"))).await?;
        let remaining_ms = response
            .headers()
            .get("x-localhub-remaining-ms")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&ms| ms <= crate::clipboard::TTL_MS)
            .ok_or(Failure::Invalid)?;
        let text =
            String::from_utf8(body(response, MAX_TEXT).await?).map_err(|_| Failure::Invalid)?;
        Ok(Preview { text, remaining_ms })
    }

    pub async fn accept(&self, id: Uuid) -> Result<String> {
        let response = send(self.request(Method::POST, &format!("inbox/{id}/accept"))).await?;
        String::from_utf8(body(response, MAX_TEXT).await?).map_err(|_| Failure::Invalid)
    }

    pub async fn dismiss(&self, id: Uuid) -> Result<()> {
        send(self.request(Method::DELETE, &format!("inbox/{id}"))).await?;
        Ok(())
    }
}

impl State {
    pub fn window_for(&self, to: Peer) -> Result<&str> {
        if !self.enabled {
            return Err(Failure::Disabled);
        }
        if !self.recipients.iter().any(|recipient| recipient.peer == to) {
            return Err(Failure::Unavailable);
        }
        self.send_window.as_deref().ok_or(Failure::Invalid)
    }
}

async fn send(request: RequestBuilder) -> Result<Response> {
    let response = request.send().await.map_err(|_| Failure::Network)?;
    match response.status() {
        status if status.is_success() => Ok(response),
        StatusCode::UNAUTHORIZED => Err(Failure::Unauthorized),
        StatusCode::FORBIDDEN => Err(Failure::Disabled),
        StatusCode::NOT_FOUND => Err(Failure::Unavailable),
        StatusCode::CONFLICT => Err(Failure::Stale),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => Err(Failure::Busy),
        StatusCode::PAYLOAD_TOO_LARGE => Err(Failure::TextSize),
        _ => Err(Failure::Invalid),
    }
}

async fn body(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Network)? {
        if chunk.len() > limit - bytes.len() {
            return Err(Failure::Invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn json<T: DeserializeOwned>(request: RequestBuilder, limit: usize) -> Result<T> {
    serde_json::from_slice(&body(send(request).await?, limit).await?).map_err(|_| Failure::Invalid)
}
