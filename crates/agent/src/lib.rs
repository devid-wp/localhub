use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};
pub mod transport;
use localhub_core::{Capacity, Gpu, Snapshot, now_ms};
use std::{fs, io, path::PathBuf, time::Duration};
use tokio::time::timeout;
mod rates;
mod sensors;
use uuid::Uuid;

fn read(path: &str) -> Option<String> {
    let s = fs::read_to_string(path).ok()?.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

pub fn device_id(dir: PathBuf) -> io::Result<Uuid> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other("unsafe device state directory"));
    }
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
        fs::File::open(&dir)?.sync_all()?;
        if let Err(e) = result
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
    }
    if !path.symlink_metadata()?.is_file() || path.symlink_metadata()?.nlink() != 1 {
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
use localhub_core::{Advanced, Battery, Graphics, Mount, Temperature};

fn parse_nvidia(text: &str) -> Option<Vec<(Gpu, Graphics)>> {
    let rows: Vec<_> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.rsplitn(3, ',');
            let fan = parts
                .next()?
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|n| *n <= 100);
            let watts = parts
                .next()?
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| (0.0..=100000.).contains(n));
            let (index, rest) = parts.next()?.split_once(',')?;
            let index = index.trim().parse::<u32>().ok()?;
            let g = gpu(rest)?;
            let advanced = Graphics {
                name: format!("NVIDIA {index}"),
                percent: g.utilization_percent,
                used_bytes: g.vram_used_bytes,
                total_bytes: g.vram_total_bytes,
                celsius: g.temperature_c.map(f64::from),
                watts,
                fan_percent: fan,
                fan_rpm: None,
            };
            Some((g, advanced))
        })
        .take(64)
        .collect();
    (!rows.is_empty()).then_some(rows)
}
type NvidiaSample = Vec<(Gpu, Graphics)>;
use localhub_core::collector_health::Failure;

async fn nvidia() -> Result<Option<NvidiaSample>, Failure> {
    let Some(binary) = std::env::var_os("PATH").as_deref().and_then(|path| {
        std::env::split_paths(path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("nvidia-smi"))
            .find(|p| p.is_file())
    }) else {
        return Ok(None);
    };
    let query = "--query-gpu=index,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,fan.speed";
    let mut child = tokio::process::Command::new(binary)
        .args([query, "--format=csv,noheader,nounits"])
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| Failure::Failed)?;
    use tokio::io::AsyncReadExt;
    let mut output = Vec::new();
    let mut stdout = child.stdout.take().ok_or(Failure::Failed)?.take(32769);
    timeout(Duration::from_secs(2), async {
        stdout.read_to_end(&mut output).await?;
        if output.len() > 32768 {
            return Ok(false);
        }
        Ok::<_, std::io::Error>(child.wait().await?.success())
    })
    .await
    .map_err(|_| Failure::Timeout)?
    .map_err(|_| Failure::Failed)?
    .then_some(())
    .ok_or(Failure::Failed)?;
    Ok(parse_nvidia(
        std::str::from_utf8(&output).map_err(|_| Failure::Failed)?,
    ))
}

// One thread and a bounded mailbox per blocking group. A stalled driver or
// mount can't block the runtime, queue unlimited work or hold up shutdown.
struct Worker<T>(std::sync::mpsc::SyncSender<tokio::sync::oneshot::Sender<T>>);
impl<T: Send + 'static> Worker<T> {
    fn new(mut collect: impl FnMut() -> T + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<tokio::sync::oneshot::Sender<T>>(1);
        let _ = std::thread::Builder::new().spawn(move || {
            for reply in rx {
                if !reply.is_closed() {
                    let _ = reply.send(collect());
                }
            }
        });
        Self(tx)
    }
    async fn get(&self) -> Result<T, Failure> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.0.try_send(tx).map_err(|err| match err {
            std::sync::mpsc::TrySendError::Full(_) => Failure::Busy,
            std::sync::mpsc::TrySendError::Disconnected(_) => Failure::Failed,
        })?;
        timeout(Duration::from_millis(1500), rx)
            .await
            .map_err(|_| Failure::Timeout)?
            .map_err(|_| Failure::Failed)
    }
}
pub struct Collector {
    rates: Worker<rates::Rates>,
    mounts: Worker<Option<Vec<Mount>>>,
    temperatures: Worker<Option<Vec<Temperature>>>,
    batteries: Worker<Option<Vec<Battery>>>,
    graphics: Worker<Vec<Graphics>>,
    base: Worker<Snapshot>,
}
impl Default for Collector {
    fn default() -> Self {
        let mut sampler = rates::Sampler::default();
        Self {
            base: Worker::new(base_snapshot),
            rates: Worker::new(move || sampler.sample()),
            mounts: Worker::new(sensors::mounts),
            temperatures: Worker::new(sensors::temperatures),
            batteries: Worker::new(sensors::batteries),
            graphics: Worker::new(|| sensors::amd(std::path::Path::new("/sys/class/drm"))),
        }
    }
}
impl Collector {
    pub async fn sample(&self, device_id: Uuid) -> Snapshot {
        self.sample_report(device_id).await.0
    }

    pub async fn sample_report(&self, device_id: Uuid) -> (Snapshot, Vec<(&'static str, Failure)>) {
        let (rates, mounts, temperatures, batteries, graphics, nv, base) = tokio::join!(
            self.rates.get(),
            self.mounts.get(),
            self.temperatures.get(),
            self.batteries.get(),
            self.graphics.get(),
            nvidia(),
            self.base.get()
        );
        let issues = [
            ("base", base.as_ref().err()),
            ("rates", rates.as_ref().err()),
            ("mounts", mounts.as_ref().err()),
            ("temperatures", temperatures.as_ref().err()),
            ("batteries", batteries.as_ref().err()),
            ("graphics", graphics.as_ref().err()),
            ("nvidia", nv.as_ref().err()),
        ]
        .into_iter()
        .filter_map(|(group, failure)| failure.map(|&failure| (group, failure)))
        .collect();
        let rates = rates.unwrap_or_default();
        let mut graphics = graphics.unwrap_or_default();
        let nvidia = nv.ok().flatten().map(|rows| {
            rows.into_iter()
                .map(|(gpu, extra)| {
                    graphics.push(extra);
                    gpu
                })
                .collect()
        });
        graphics.truncate(64);
        let mut snapshot = base.unwrap_or_else(|_| Snapshot {
            version: 1,
            device_id,
            sampled_at_ms: now_ms(),
            ..Default::default()
        });
        let used = |c: &Capacity| c.total_bytes.checked_sub(c.available_bytes);
        let advanced = Advanced {
            cores: rates.cores,
            load: sensors::load(),
            temperatures: temperatures.ok().flatten(),
            ram_used_bytes: snapshot.ram.as_ref().and_then(used),
            swap_used_bytes: snapshot.swap.as_ref().and_then(used),
            memory_psi: read("/proc/pressure/memory").and_then(|s| sensors::pressure(&s)),
            io_psi: read("/proc/pressure/io").and_then(|s| sensors::pressure(&s)),
            mounts: mounts.ok().flatten(),
            disks: rates.disks,
            interfaces: rates.interfaces,
            graphics: (!graphics.is_empty()).then_some(graphics),
            batteries: batteries.ok().flatten(),
            processes: rates.processes,
        };
        snapshot.device_id = device_id;
        snapshot.sampled_at_ms = now_ms();
        snapshot.cpu_percent = rates.cpu;
        snapshot.nvidia = nvidia;
        snapshot.advanced = Some(advanced);
        (snapshot, issues)
    }
}
fn base_snapshot() -> Snapshot {
    let mem = read("/proc/meminfo").unwrap_or_default();
    let ram = memory(&mem, "MemTotal:", "MemAvailable:");
    let swap = memory(&mem, "SwapTotal:", "SwapFree:");
    Snapshot {
        version: 1,
        hostname: read("/proc/sys/kernel/hostname"),
        kernel: read("/proc/sys/kernel/osrelease"),
        os: read("/etc/os-release").and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_owned())
            })
        }),
        uptime_seconds: read("/proc/uptime").and_then(|s| s.split('.').next()?.parse().ok()),
        ram,
        swap,
        root_disk: disk(),
        ..Default::default()
    }
}
pub async fn snapshot(id: Uuid) -> Snapshot {
    Collector::default().sample(id).await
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
        assert!(parse_nvidia("").is_none());
        let multi =
            parse_nvidia("0, 30, 20, 2000, 42, 30.5, N/A\n1, N/A, 100, 400, 50, N/A, 20").unwrap();
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[0].1.watts, Some(30.5));
        assert_eq!(multi[1].1.fan_percent, Some(20));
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
