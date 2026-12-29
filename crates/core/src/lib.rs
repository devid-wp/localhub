use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub version: u8,
    pub device_id: Uuid,
    pub sampled_at_ms: u64,
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub uptime_seconds: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub ram: Option<Capacity>,
    pub swap: Option<Capacity>,
    pub root_disk: Option<Capacity>,
    pub nvidia: Option<Vec<Gpu>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capacity {
    pub total_bytes: u64,
    pub available_bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gpu {
    pub utilization_percent: Option<u8>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub temperature_c: Option<i16>,
}

impl Snapshot {
    pub fn valid(&self) -> bool {
        self.version == 1
            && !self.device_id.is_nil()
            && self.sampled_at_ms > 0
            && self.sampled_at_ms <= now_ms() + 60000
            && [&self.hostname, &self.os, &self.kernel]
                .into_iter()
                .flatten()
                .all(|s| !s.trim().is_empty() && s.len() <= 256 && !s.contains(char::is_control))
            && self.cpu_percent.is_none_or(|v| (0.0..=100.0).contains(&v))
            && [&self.ram, &self.swap, &self.root_disk]
                .into_iter()
                .flatten()
                .all(|c| c.available_bytes <= c.total_bytes)
            && self.nvidia.as_ref().is_none_or(|gs| {
                gs.len() <= 64
                    && gs.iter().all(|g| {
                        g.utilization_percent.is_none_or(|v| v <= 100)
                            && g.temperature_c.is_none_or(|v| (-273..=250).contains(&v))
                            && g.vram_used_bytes
                                .zip(g.vram_total_bytes)
                                .is_none_or(|(u, t)| u <= t)
                    })
            })
    }
}

use std::{env, io::Read, net::SocketAddr, os::unix::fs::PermissionsExt};
pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub fn address() -> Result<SocketAddr, Error> {
    let addr: SocketAddr = match env::var("LOCALHUB_ADDR") {
        Ok(s) => s.parse()?,
        Err(env::VarError::NotPresent) => "127.0.0.1:8787".parse()?,
        Err(e) => return Err(e.into()),
    };
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return Err("LOCALHUB_ADDR requires a loopback IP and nonzero port".into());
    }
    Ok(addr)
}
pub fn token() -> Result<String, Error> {
    let file =
        std::fs::File::open(env::var_os("LOCALHUB_TOKEN_FILE").ok_or("set LOCALHUB_TOKEN_FILE")?)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        return Err("use a private token file (chmod 600)".into());
    }
    let mut s = String::new();
    file.take(260).read_to_string(&mut s)?;
    let token = s.trim_end_matches(['\r', '\n']);
    if s.len() >= 260
        || !(32..=256).contains(&token.len())
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
    {
        return Err("expected a 32–256 character bearer token".into());
    }
    Ok(token.to_owned())
}
