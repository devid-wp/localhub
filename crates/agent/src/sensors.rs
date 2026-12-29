use super::read;
use localhub_core::{Battery, Graphics, Mount, Pressure, Temperature};
use std::{
    fs,
    path::{Path, PathBuf},
    str::FromStr,
};

fn children(path: impl AsRef<Path>) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
}
fn field(path: &Path, name: &str) -> Option<String> {
    read(path.join(name).to_str()?)
}
fn number<T: FromStr>(path: &Path, name: &str) -> Option<T> {
    field(path, name)?.parse().ok()
}
fn watts(path: &Path, name: &str) -> Option<f64> {
    Some(number::<u64>(path, name)? as f64 / 1e6)
}
pub fn batteries() -> Option<Vec<Battery>> {
    let list: Vec<_> = children("/sys/class/power_supply")
        .filter_map(|p| {
            if field(&p, "type")? != "Battery" || field(&p, "present").as_deref() == Some("0") {
                return None;
            }
            let watts = watts(&p, "power_now").or_else(|| {
                Some(
                    number::<i64>(&p, "current_now")?.unsigned_abs() as f64
                        * number::<u64>(&p, "voltage_now")? as f64
                        / 1e12,
                )
            });
            Some(Battery {
                name: p.file_name()?.to_str()?.into(),
                percent: number::<u8>(&p, "capacity").filter(|n| *n <= 100),
                status: field(&p, "status"),
                watts,
            })
        })
        .take(32)
        .collect();
    (!list.is_empty()).then_some(list)
}
fn temperature(path: &Path, name: &str) -> Option<f64> {
    let value = number::<i64>(path, name)? as f64 / 1000.;
    (-273.0..=250.).contains(&value).then_some(value)
}
pub fn temperatures() -> Option<Vec<Temperature>> {
    let mut out = Vec::new();
    for dir in children("/sys/class/hwmon") {
        let Some(name) = field(&dir, "name") else {
            continue;
        };
        if !matches!(
            name.as_str(),
            "coretemp" | "k10temp" | "zenpower" | "cpu_thermal" | "x86_pkg_temp" | "k8temp"
        ) {
            continue;
        }
        for file in children(&dir) {
            let Some(file) = file.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file.starts_with("temp")
                && let Some(key) = file.strip_suffix("_input")
                && let Some(celsius) = temperature(&dir, file)
            {
                let label = field(&dir, &format!("{key}_label")).unwrap_or_else(|| key.into());
                out.push(Temperature {
                    sensor: format!("{name} {label}"),
                    celsius,
                });
            }
        }
    }
    if out.is_empty() {
        for dir in children("/sys/class/thermal") {
            if let Some(sensor) = field(&dir, "type")
                && (sensor.contains("cpu") || sensor == "x86_pkg_temp")
                && let Some(celsius) = temperature(&dir, "temp")
            {
                out.push(Temperature { sensor, celsius });
            }
        }
    }
    out.truncate(256);
    (!out.is_empty()).then_some(out)
}
pub fn amd(root: &Path) -> Vec<Graphics> {
    children(root)
        .filter_map(|p| {
            let id = p
                .file_name()?
                .to_str()?
                .strip_prefix("card")?
                .parse::<u32>()
                .ok()?;
            let d = p.join("device");
            if field(&d, "vendor")? != "0x1002" {
                return None;
            }
            let hw =
                children(d.join("hwmon")).find(|h| field(h, "name").as_deref() == Some("amdgpu"));
            Some(Graphics {
                name: format!("AMD card{id}"),
                percent: number::<u8>(&d, "gpu_busy_percent").filter(|v| *v <= 100),
                used_bytes: number(&d, "mem_info_vram_used"),
                total_bytes: number(&d, "mem_info_vram_total"),
                celsius: hw.as_ref().and_then(|h| temperature(h, "temp1_input")),
                watts: hw
                    .as_ref()
                    .and_then(|h| watts(h, "power1_average").or_else(|| watts(h, "power1_input"))),
                fan_rpm: hw.as_ref().and_then(|h| number(h, "fan1_input")),
                fan_percent: None,
            })
        })
        .take(64)
        .collect()
}

pub fn load() -> Option<[f64; 3]> {
    let line = read("/proc/loadavg")?;
    let mut fields = line.split_whitespace();
    let mut next = || {
        fields
            .next()?
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.)
    };
    Some([next()?, next()?, next()?])
}
pub fn pressure(data: &str) -> Option<Pressure> {
    let row = |name: &str| {
        let mut fields = data
            .lines()
            .find_map(|l| l.strip_prefix(name))?
            .split_whitespace();
        let mut value = |key: &str| {
            fields
                .next()?
                .strip_prefix(key)?
                .parse::<f64>()
                .ok()
                .filter(|n| (0.0..=100.).contains(n))
        };
        Some([value("avg10=")?, value("avg60=")?, value("avg300=")?])
    };
    let p = Pressure {
        some: row("some "),
        full: row("full "),
    };
    (p.some.is_some() || p.full.is_some()).then_some(p)
}
pub fn mounts() -> Option<Vec<Mount>> {
    let data = read("/proc/self/mountinfo")?;
    let mut seen = std::collections::BTreeSet::new();
    let items = data
        .lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let raw = left.split_whitespace().nth(4)?;
            let mut fields = right.split_whitespace();
            let fs_type = fields.next()?;
            let source = fields.next()?;
            if raw != "/"
                && !source.starts_with("/dev/")
                && !matches!(
                    fs_type,
                    "btrfs"
                        | "bcachefs"
                        | "ext2"
                        | "ext3"
                        | "ext4"
                        | "xfs"
                        | "vfat"
                        | "exfat"
                        | "f2fs"
                        | "zfs"
                        | "ntfs"
                        | "ntfs3"
                        | "cifs"
                        | "nfs"
                        | "nfs4"
                        | "fuse.sshfs"
                        | "fuseblk"
                        | "iso9660"
                        | "udf"
                )
            {
                return None;
            }
            let path = raw.replace("\\040", " ").replace("\\134", "\\");
            if path.len() > 512 || !seen.insert(path.clone()) {
                return None;
            }
            let info = rustix::fs::statvfs(path.as_str()).ok();
            let bytes = |n: fn(&rustix::fs::StatVfs) -> u64| {
                let d = info.as_ref()?;
                n(d).checked_mul(d.f_frsize)
            };
            Some(Mount {
                path,
                fs_type: fs_type.into(),
                total_bytes: bytes(|d| d.f_blocks),
                free_bytes: bytes(|d| d.f_bfree),
                available_bytes: bytes(|d| d.f_bavail),
            })
        })
        .take(256)
        .collect();
    Some(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absent_sensors() {
        assert!(amd(Path::new("/proc/self/no-drm")).is_empty());
        assert!(temperature(Path::new("/proc/self"), "no_sensor").is_none());
        assert!(pressure("some avg10=no").is_none());
        assert_eq!(
            pressure("some avg10=0.12 avg60=0.33 avg300=0.44 total=6")
                .unwrap()
                .some,
            Some([0.12, 0.33, 0.44])
        );
    }

    #[test]
    fn multiple_amd_cards_and_missing_hwmon() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        for n in [0, 1] {
            let d = root.join(format!("card{n}/device"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("vendor"), "0x1002").unwrap();
            fs::write(d.join("gpu_busy_percent"), "36").unwrap();
        }
        let hw = root.join("card0/device/hwmon/hwmon4");
        fs::create_dir_all(&hw).unwrap();
        for (file, v) in [
            ("name", "amdgpu"),
            ("temp1_input", "49500"),
            ("fan1_input", "1200"),
            ("power1_average", "47500000"),
        ] {
            fs::write(hw.join(file), v).unwrap();
        }
        let mut cards = amd(&root);
        cards.sort_by_key(|c| c.name.clone());
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].celsius, Some(49.5));
        assert_eq!(cards[0].watts, Some(47.5));
        assert_eq!(cards[0].fan_rpm, Some(1200));
        assert_eq!(cards[1].percent, Some(36));
        assert!(cards[1].watts.is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
