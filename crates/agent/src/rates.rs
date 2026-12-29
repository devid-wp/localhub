use super::{read, ticks, usage};
use localhub_core::{Core, Disk, Interface, Process, Processes};
use std::{
    collections::BTreeMap,
    fs,
    time::{Duration, Instant},
};

type Counters = BTreeMap<String, [u64; 2]>;
struct Frame {
    at: Instant,
    cpus: BTreeMap<String, [u64; 8]>,
    disks: Option<Counters>,
    net: Option<Counters>,
    tasks: Option<BTreeMap<(u32, u64), (Process, u64)>>,
}

fn tasks() -> Option<BTreeMap<(u32, u64), (Process, u64)>> {
    let mut out = BTreeMap::new();
    for path in fs::read_dir("/proc")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.as_encoded_bytes().iter().all(u8::is_ascii_digit))
        })
        .take(32768)
    {
        let Some((key, p, ticks)) = fs::read_to_string(path.join("stat"))
            .ok()
            .and_then(|line| task(&line))
        else {
            continue;
        };
        out.insert(key, (p, ticks));
    }
    Some(out)
}
fn task(line: &str) -> Option<((u32, u64), Process, u64)> {
    // stat fields 14,15,22,24. comm may itself contain ')' or spaces.
    let (prefix, rest) = line.rsplit_once(") ")?;
    let (pid, name) = prefix.split_once(" (")?;
    let pid = pid.parse().ok()?;
    let fields: Vec<_> = rest.split_whitespace().take(22).collect();
    let value = |i: usize| fields.get(i)?.parse::<u64>().ok();
    let name = name.replace(char::is_control, "?");
    if name.is_empty() {
        return None;
    }
    Some((
        (pid, value(19)?),
        Process {
            pid,
            name,
            cpu_percent: None,
            rss_bytes: value(21)?.checked_mul(rustix::param::page_size() as u64),
        },
        value(11)?.checked_add(value(12)?)?,
    ))
}

fn block(line: &str) -> Option<(String, [u64; 2])> {
    let v: Vec<_> = line.split_whitespace().take(10).collect();
    let name = *v.get(2)?;
    if name.starts_with("loop")
        || name.starts_with("ram")
        || fs::metadata(format!("/sys/class/block/{name}/partition")).is_ok()
    {
        return None;
    }
    Some((
        name.into(),
        [v.get(5)?.parse().ok()?, v.get(9)?.parse().ok()?],
    ))
}
fn network(line: &str) -> Option<(String, [u64; 2])> {
    let (name, s) = line.rsplit_once(':')?;
    let name = name.trim();
    if name == "lo" && std::env::var("LOCALHUB_LOOPBACK").as_deref() != Ok("1") {
        return None;
    }
    let mut fields = s.split_whitespace();
    Some((
        name.into(),
        [fields.next()?.parse().ok()?, fields.nth(7)?.parse().ok()?],
    ))
}
impl Frame {
    fn read() -> Self {
        let at = Instant::now();
        let cpus = read("/proc/stat")
            .unwrap_or_default()
            .lines()
            .take_while(|l| l.starts_with("cpu"))
            .filter_map(|line| {
                let (name, nums) = line.split_once(' ')?;
                Some((name.into(), ticks(&format!("cpu {nums}"))?))
            })
            .collect();
        Self {
            at,
            cpus,
            disks: read("/proc/diskstats").map(|s| s.lines().filter_map(block).collect()),
            net: read("/proc/net/dev").map(|s| s.lines().filter_map(network).collect()),
            tasks: (std::env::var("LOCALHUB_PROCESSES").as_deref() == Ok("1"))
                .then(tasks)
                .flatten(),
        }
    }
}

fn rate(old: Option<u64>, new: u64, elapsed: Duration, scale: u64) -> Option<u64> {
    let change = new.checked_sub(old?)? as u128;
    (change * scale as u128 * 1_000_000_000)
        .checked_div(elapsed.as_nanos())?
        .try_into()
        .ok()
}

#[derive(Default)]
pub struct Rates {
    pub cpu: Option<f64>,
    pub cores: Option<Vec<Core>>,
    pub disks: Option<Vec<Disk>>,
    pub interfaces: Option<Vec<Interface>>,
    pub processes: Option<Processes>,
}
#[derive(Default)]
pub struct Sampler(Option<Frame>);
impl Sampler {
    pub fn sample(&mut self) -> Rates {
        let prev = self.0.take().unwrap_or_else(|| {
            let frame = Frame::read();
            std::thread::sleep(Duration::from_millis(250));
            frame
        });
        let frame = Frame::read();
        let elapsed = frame.at.duration_since(prev.at);
        let cpu = |key: &str| usage(*prev.cpus.get(key)?, *frame.cpus.get(key)?);
        let cores: Vec<_> = frame
            .cpus
            .keys()
            .filter_map(|k| {
                let id = k.strip_prefix("cpu")?.parse().ok()?;
                Some(Core {
                    id,
                    percent: cpu(k),
                    frequency_khz: read(&format!(
                        "/sys/devices/system/cpu/{k}/cpufreq/scaling_cur_freq"
                    ))
                    .and_then(|s| s.parse().ok()),
                })
            })
            .take(1024)
            .collect();
        let delta = |before: &Option<Counters>, name: &str, v: &[u64; 2], scale| {
            let old = before.as_ref().and_then(|c| c.get(name));
            [0, 1].map(|i| rate(old.map(|p| p[i]), v[i], elapsed, scale))
        };
        let disks = frame.disks.as_ref().map(|d| {
            d.iter()
                .take(256)
                .map(|(name, v)| {
                    let [read_bps, write_bps] = delta(&prev.disks, name, v, 512);
                    Disk {
                        name: name.clone(),
                        read_bps,
                        write_bps,
                    }
                })
                .collect()
        });
        let interfaces = frame.net.as_ref().map(|d| {
            d.iter()
                .take(256)
                .map(|(name, v)| {
                    let [rx_bps, tx_bps] = delta(&prev.net, name, v, 1);
                    Interface {
                        name: name.clone(),
                        rx_bps,
                        tx_bps,
                        state: read(&format!("/sys/class/net/{name}/operstate")),
                    }
                })
                .collect()
        });
        let processes = frame.tasks.as_ref().map(|tasks| {
            let mut rows: Vec<_> = tasks
                .iter()
                .map(|(key, (p, total))| {
                    let mut row = p.clone();
                    row.cpu_percent = prev
                        .tasks
                        .as_ref()
                        .and_then(|t| t.get(key))
                        .and_then(|(_, n)| total.checked_sub(*n))
                        .map(|d| {
                            100. * d as f64
                                / rustix::param::clock_ticks_per_second() as f64
                                / elapsed.as_secs_f64()
                        });
                    row
                })
                .collect();
            rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.rss_bytes));
            let ram = rows.iter().take(5).cloned().collect();
            rows.retain(|p| p.cpu_percent.is_some());
            rows.sort_unstable_by(|a, b| {
                b.cpu_percent
                    .partial_cmp(&a.cpu_percent)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            rows.truncate(5);
            Processes { cpu: rows, ram }
        });
        let rates = Rates {
            cpu: cpu("cpu"),
            cores: (!cores.is_empty()).then_some(cores),
            disks,
            interfaces,
            processes,
        };
        self.0 = Some(frame);
        rates
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reset_and_hotplug() {
        let dt = Duration::from_secs(2);
        assert_eq!(rate(Some(7), 9, dt, 512), Some(512));
        assert_eq!(rate(Some(9), 7, dt, 1), None);
        assert_eq!(rate(None, 7, dt, 1), None);
        assert_eq!(rate(Some(0), 7, Duration::ZERO, 1), None);
        assert_eq!(network(" eth0: 41 0 0 0 0 0 0 0 59").unwrap().1, [41, 59]);
    }

    #[test]
    fn stat_comm_and_pid_reuse() {
        let line = "45 (worker ) name) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21";
        let (key, row, ticks) = task(line).unwrap();
        assert_eq!(row.name, "worker ) name");
        assert_eq!(ticks, 23);
        assert_eq!(row.rss_bytes, Some(21 * rustix::param::page_size() as u64));
        assert_eq!(key, (45, 19));
        assert_ne!(key, task(&line.replace(" 19 ", " 999 ")).unwrap().0);
        assert!(task("1 (broken) R").is_none());
    }
}
