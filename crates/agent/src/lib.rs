use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};
pub mod transport;
use localhub_core::{Capacity, Gpu, Snapshot, now_ms};
use std::{fs, io, path::PathBuf, time::Duration};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

fn read(path: &str) -> Option<String> {
    let s = fs::read_to_string(path).ok()?.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

pub fn device_id(dir: PathBuf) -> io::Result<Uuid> {
    fs::create_dir_all(&dir)?;
    let path = dir.join("device-id");
    if !path.try_exists()? {
        let id = Uuid::new_v4();
        let tmp = dir.join(id.to_string());
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(id.to_string().as_bytes())?;
        file.sync_all()?;
        let result = fs::hard_link(&tmp, &path);
        fs::remove_file(tmp)?;
        if let Err(e) = result
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
    }
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("invalid device-id path"));
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    fs::read_to_string(path)?
        .trim()
        .parse::<Uuid>()
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid saved device-id"))
}

fn ticks(s: &str) -> Option<[u64; 8]> {
    let mut fields = s.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let mut values = [0; 8];
    for v in &mut values {
        *v = fields.next()?.parse().ok()?
    }
    Some(values)
}
fn usage(a: [u64; 8], b: [u64; 8]) -> Option<f64> {
    let mut total = 0u64;
    let mut idle = 0;
    for (i, (x, y)) in a.into_iter().zip(b).enumerate() {
        let d = y.checked_sub(x)?;
        total = total.checked_add(d)?;
        if matches!(i, 3 | 4) {
            idle += d
        }
    }
    (total > 0).then(|| 100.0 * (total - idle) as f64 / total as f64)
}
fn memory(s: &str, total: &str, available: &str) -> Option<Capacity> {
    let bytes = |key: &str| {
        let mut fields = s
            .lines()
            .find_map(|l| l.strip_prefix(key))?
            .split_whitespace();
        let n = fields.next()?.parse::<u64>().ok()?;
        (fields.next()? == "kB").then_some(())?;
        n.checked_mul(1024)
    };
    Some(Capacity {
        total_bytes: bytes(total)?,
        available_bytes: bytes(available)?,
    })
}
fn disk() -> Option<Capacity> {
    let d = rustix::fs::statvfs("/").ok()?;
    Some(Capacity {
        total_bytes: d.f_blocks.checked_mul(d.f_frsize)?,
        available_bytes: d.f_bavail.checked_mul(d.f_frsize)?,
    })
}
fn gpu(line: &str) -> Option<Gpu> {
    let fields: Vec<_> = line.split(',').map(str::trim).collect();
    let [u, used, total, t] = fields.as_slice() else {
        return None;
    };
    let mib = |v: &str| v.parse::<u64>().ok()?.checked_mul(1048576);
    Some(Gpu {
        utilization_percent: u.parse().ok(),
        vram_used_bytes: mib(used),
        vram_total_bytes: mib(total),
        temperature_c: t.parse().ok(),
    })
}
async fn nvidia() -> Option<Vec<Gpu>> {
    let out = timeout(
        Duration::from_secs(2),
        tokio::process::Command::new("nvidia-smi")
            .args([
                "--query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu",
                "--format=csv,noheader,nounits",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    std::str::from_utf8(&out.stdout)
        .ok()?
        .lines()
        .map(gpu)
        .collect()
}
async fn cpu() -> Option<f64> {
    let a = ticks(&read("/proc/stat")?)?;
    sleep(Duration::from_millis(250)).await;
    usage(a, ticks(&read("/proc/stat")?)?)
}
pub async fn snapshot(device_id: Uuid) -> Snapshot {
    let (cpu_percent, nvidia) = tokio::join!(cpu(), nvidia());
    let mem = read("/proc/meminfo").unwrap_or_default();
    Snapshot {
        version: 1,
        device_id,
        sampled_at_ms: now_ms(),
        cpu_percent,
        nvidia,
        hostname: read("/proc/sys/kernel/hostname"),
        kernel: read("/proc/sys/kernel/osrelease"),
        os: read("/etc/os-release").and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_owned())
            })
        }),
        uptime_seconds: read("/proc/uptime").and_then(|s| s.split('.').next()?.parse().ok()),
        ram: memory(&mem, "MemTotal:", "MemAvailable:"),
        swap: memory(&mem, "SwapTotal:", "SwapFree:"),
        root_disk: disk(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counters() {
        let b = ticks("cpu 20 0 5 70 5 0 0 0 20").unwrap();
        assert_eq!(usage([0; 8], b), Some(25.));
        assert_eq!(usage(b, b), None);
        assert_eq!(usage(b, [0; 8]), None);
        assert!(ticks("cpu bad").is_none());
    }
    #[test]
    fn sensors() {
        assert!(memory("", "a", "b").is_none());
        assert_eq!(
            memory("A: 3 kB\nB: 1 kB", "A:", "B:")
                .unwrap()
                .available_bytes,
            1024
        );
        let g = gpu("N/A, 4, 8, 44").unwrap();
        assert_eq!(g.utilization_percent, None);
        assert_eq!(g.vram_used_bytes, Some(4194304));
    }
    #[tokio::test]
    async fn protocol() {
        let mut s = snapshot(Uuid::new_v4()).await;
        assert!(s.valid());
        s.cpu_percent = Some(101.);
        assert!(!s.valid());
        s.cpu_percent = None;
        s.version = 2;
        assert!(!s.valid());
    }
}
