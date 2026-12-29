use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_TEXT: usize = 64 * 1024;
pub const TTL_MS: u64 = 60_000;
pub const AGENT_ID_HEADER: &str = "x-localhub-device";
pub const WINDOW_HEADER: &str = "x-localhub-clipboard-window";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Agent,
    Viewer,
}
impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Viewer => "viewer",
        }
    }
}
impl std::str::FromStr for Kind {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "agent" => Ok(Self::Agent),
            "viewer" => Ok(Self::Viewer),
            _ => Err("expected agent or viewer"),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Peer {
    pub kind: Kind,
    pub id: Uuid,
}
#[derive(Deserialize, Serialize)]
pub struct Recipient {
    pub peer: Peer,
    pub label: String,
}
#[derive(Deserialize, Serialize)]
pub struct Incoming {
    pub id: Uuid,
    pub sender: Recipient,
    pub bytes: usize,
    pub remaining_ms: u64,
}
#[derive(Deserialize, Serialize)]
pub struct State {
    pub enabled: bool,
    pub recipients: Vec<Recipient>,
    pub incoming: Vec<Incoming>,
    pub send_window: Option<String>,
}
