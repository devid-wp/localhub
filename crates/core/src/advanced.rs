use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advanced {
    pub cores: Option<Vec<Core>>,
    pub load: Option<[f64; 3]>,
    pub temperatures: Option<Vec<Temperature>>,
    pub ram_used_bytes: Option<u64>,
    pub swap_used_bytes: Option<u64>,
    pub memory_psi: Option<Pressure>,
    pub io_psi: Option<Pressure>,
    pub mounts: Option<Vec<Mount>>,
    pub disks: Option<Vec<Disk>>,
    pub interfaces: Option<Vec<Interface>>,
    pub graphics: Option<Vec<Graphics>>,
    pub batteries: Option<Vec<Battery>>,
    pub processes: Option<Processes>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Core {
    pub id: u32,
    pub percent: Option<f64>,
    pub frequency_khz: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Temperature {
    pub sensor: String,
    pub celsius: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pressure {
    pub some: Option<[f64; 3]>,
    pub full: Option<[f64; 3]>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub path: String,
    pub fs_type: String,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    pub name: String,
    pub read_bps: Option<u64>,
    pub write_bps: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Interface {
    pub name: String,
    pub state: Option<String>,
    pub rx_bps: Option<u64>,
    pub tx_bps: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Graphics {
    pub name: String,
    pub percent: Option<u8>,
    pub used_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub celsius: Option<f64>,
    pub watts: Option<f64>,
    pub fan_rpm: Option<u64>,
    pub fan_percent: Option<u8>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Battery {
    pub name: String,
    pub percent: Option<u8>,
    pub status: Option<String>,
    pub watts: Option<f64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: Option<f64>,
    pub rss_bytes: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Processes {
    pub cpu: Vec<Process>,
    pub ram: Vec<Process>,
}

fn text(v: &str) -> bool {
    !v.is_empty() && v.len() <= 512 && !v.contains(char::is_control)
}
fn percent(v: f64) -> bool {
    (0.0..=100.).contains(&v)
}
fn temp(v: f64) -> bool {
    (-273.0..=250.).contains(&v)
}
fn power(v: f64) -> bool {
    (0.0..=100000.).contains(&v)
}
fn check<T>(items: &Option<Vec<T>>, max: usize, test: impl Fn(&T) -> bool) -> bool {
    items
        .as_ref()
        .is_none_or(|v| v.len() <= max && v.iter().all(test))
}
impl Advanced {
    pub fn valid(&self) -> bool {
        check(&self.cores, 1024, |c| c.percent.is_none_or(percent))
            && self
                .load
                .is_none_or(|a| a.into_iter().all(|n| (0.0..=1e9).contains(&n)))
            && check(&self.temperatures, 256, |t| {
                text(&t.sensor) && temp(t.celsius)
            })
            && [&self.memory_psi, &self.io_psi]
                .into_iter()
                .flatten()
                .all(|p| {
                    [p.some, p.full]
                        .into_iter()
                        .flatten()
                        .flatten()
                        .all(percent)
                })
            && check(&self.mounts, 256, |m| {
                text(&m.path)
                    && text(&m.fs_type)
                    && [m.available_bytes, m.free_bytes]
                        .into_iter()
                        .flatten()
                        .all(|n| m.total_bytes.is_none_or(|t| n <= t))
            })
            && check(&self.disks, 256, |d| text(&d.name))
            && check(&self.interfaces, 256, |i| {
                text(&i.name) && i.state.as_deref().is_none_or(text)
            })
            && check(&self.graphics, 64, |g| {
                text(&g.name)
                    && g.percent.is_none_or(|v| v <= 100)
                    && g.fan_percent.is_none_or(|v| v <= 100)
                    && g.celsius.is_none_or(temp)
                    && g.watts.is_none_or(power)
                    && g.used_bytes.zip(g.total_bytes).is_none_or(|(u, t)| u <= t)
            })
            && check(&self.batteries, 32, |b| {
                text(&b.name)
                    && b.status.as_deref().is_none_or(text)
                    && b.percent.is_none_or(|v| v <= 100)
                    && b.watts.is_none_or(power)
            })
            && self.processes.as_ref().is_none_or(|p| {
                [&p.cpu, &p.ram].into_iter().all(|v| {
                    v.len() <= 5
                        && v.iter().all(|x| {
                            text(&x.name) && x.cpu_percent.is_none_or(|n| (0.0..=1e7).contains(&n))
                        })
                })
            })
    }
}
