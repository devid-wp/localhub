//! Small optional heartbeat header for reporting actual collector failures.
//! Older hubs can ignore the header, and older agents can omit it.
use serde::{Deserialize, Serialize};

pub const HEADER: &str = "x-localhub-collector";
pub const GROUPS: [&str; 7] = [
    "base",
    "rates",
    "mounts",
    "temperatures",
    "batteries",
    "graphics",
    "nvidia",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Busy,
    Timeout,
    Failed,
}

impl Failure {
    pub fn label(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Timeout => "timeout",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "busy" => Some(Self::Busy),
            "timeout" => Some(Self::Timeout),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

pub fn parse(value: &str) -> Option<Vec<(String, Failure)>> {
    if value.is_empty() || value.len() > 160 {
        return None;
    }
    let mut issues = Vec::new();
    for part in value.split(',') {
        let (group, status) = part.split_once(':')?;
        if !GROUPS.contains(&group) || issues.iter().any(|(previous, _)| previous == group) {
            return None;
        }
        issues.push((group.to_owned(), Failure::parse(status)?));
    }
    Some(issues)
}

#[test]
fn diagnostic_header_is_bounded_and_allowlisted() {
    assert_eq!(parse("nvidia:timeout,base:busy").unwrap().len(), 2);
    assert!(parse("base:busy,base:timeout").is_none());
    assert!(parse("mock:busy").is_none());
    assert!(parse("base:stale").is_none());
}
