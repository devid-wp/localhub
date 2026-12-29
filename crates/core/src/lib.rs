use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advanced: Option<Advanced>,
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
            && self.advanced.as_ref().is_none_or(Advanced::valid)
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
    let path = env::var_os("LOCALHUB_TOKEN_FILE").ok_or("set LOCALHUB_TOKEN_FILE")?;
    let file = private_file(Path::new(&path))?;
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
pub fn state_dir() -> Result<PathBuf, Error> {
    let path = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/state"))
        })
        .ok_or("set an absolute XDG_STATE_HOME or HOME")?;
    Ok(path.join("localhub"))
}

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub fn private_dir(name: &str) -> Result<PathBuf, Error> {
    let path = state_dir()?.join(name);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    let parent = state_dir()?.symlink_metadata()?;
    if !parent.is_dir()
        || parent.uid() != rustix::process::getuid().as_raw()
        || parent.mode() & 0o022 != 0
    {
        return Err("unsafe LocalHub state root".into());
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("LocalHub private directory must be mode 700".into());
    }
    Ok(path)
}
pub fn private_file(path: &Path) -> Result<File, Error> {
    use rustix::fs::OFlags;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
    {
        return Err("expected an owner-only regular file (chmod 600)".into());
    }
    Ok(file)
}
pub fn private_read(path: &Path) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    private_file(path)?.take(1048577).read_to_end(&mut bytes)?;
    if bytes.len() > 1048576 {
        return Err("state file exceeds 1 MiB".into());
    }
    Ok(bytes)
}
/// Linux CLOCK_BOOTTIME includes time spent suspended.
pub fn boottime() -> std::time::Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let dir = path.parent().ok_or("missing state directory")?;
    let tmp = dir.join(Uuid::new_v4().to_string());
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| -> Result<(), Error> {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
pub fn fingerprint(bytes: &[u8]) -> String {
    use ring::digest::{SHA256, digest};
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

mod advanced;
pub use advanced::*;

#[cfg(feature = "viewer-qr")]
pub mod viewer_qr;

pub mod clipboard;

#[cfg(feature = "clipboard-client")]
pub mod clipboard_client;

#[cfg(feature = "lan-discovery")]
pub mod discovery;

pub mod collector_health;
