//! Opt-in DNS-SD. A discovered address is untrusted until the existing TLS and
//! enrollment checks pass. This module never processes or advertises credentials.
use crate::Error;
use mdns_sd::{IfKind, IfPredicate, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    time::Duration,
};

const SERVICE: &str = "_localhub._tcp.local.";
const MAX_INSTANCES: usize = 32;
const MAX_ADDRESSES: usize = 8;

pub fn enabled() -> Result<bool, Error> {
    match std::env::var("LOCALHUB_DISCOVERY").as_deref() {
        Ok("1") => Ok(true),
        Ok("0") | Err(std::env::VarError::NotPresent) => Ok(false),
        _ => Err("LOCALHUB_DISCOVERY must be 0 or 1".into()),
    }
}

pub fn dns_name(value: &str) -> Option<String> {
    let name = value.strip_suffix('.').unwrap_or(value);
    let folded = name.to_ascii_lowercase();
    let local = folded.strip_suffix(".local")?;
    (folded.len() <= 253
        && local.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        }))
    .then_some(folded)
}

pub(crate) struct Daemon(ServiceDaemon);

impl Daemon {
    fn on_private_interfaces(address: Option<Ipv4Addr>) -> Result<Self, Error> {
        let daemon = Self(ServiceDaemon::new()?);
        daemon.0.disable_interface(IfKind::All)?;
        daemon.0.enable_interface(IfKind::Predicate(IfPredicate::new(move |interface| {
            matches!(interface.ip(), IpAddr::V4(ip) if ip.is_private() && address.is_none_or(|a| a == ip))
        })))?;
        Ok(daemon)
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

pub struct Advertisement {
    daemon: Daemon,
    fullname: String,
}

impl Advertisement {
    pub fn publish(address: SocketAddrV4, hostname: &str) -> Result<Self, Error> {
        let hostname = dns_name(hostname).ok_or("discovery requires a .local TLS hostname")?;
        if !address.ip().is_private() || address.port() == 0 {
            return Err("discovery requires a private IPv4 HTTPS listener".into());
        }
        let daemon = Daemon::on_private_interfaces(Some(*address.ip()))?;
        let instance = format!(
            "LocalHub {}",
            hostname
                .split('.')
                .next()
                .unwrap_or("hub")
                .chars()
                .take(47)
                .collect::<String>()
        );
        let properties = [("v", "1")];
        let info = ServiceInfo::new(
            SERVICE,
            &instance,
            &format!("{hostname}."),
            IpAddr::V4(*address.ip()),
            address.port(),
            &properties[..],
        )?;
        let fullname = info.get_fullname().to_owned();
        daemon.0.register(info)?;
        Ok(Self { daemon, fullname })
    }

    pub async fn withdraw(&self) {
        if let Ok(result) = self.daemon.0.unregister(&self.fullname) {
            let _ = tokio::time::timeout(Duration::from_millis(250), result.recv_async()).await;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Endpoint {
    pub hostname: String,
    pub address: SocketAddrV4,
}
impl Endpoint {
    pub fn origin(&self) -> String {
        if self.address.port() == 443 {
            format!("https://{}", self.hostname)
        } else {
            format!("https://{}:{}", self.hostname, self.address.port())
        }
    }
}

pub async fn browse(expected: Option<&str>, duration: Duration) -> Result<Vec<Endpoint>, Error> {
    let daemon = Daemon::on_private_interfaces(None)?;
    let events = daemon.0.browse(SERVICE)?;
    let mut instances = BTreeMap::new();
    let end = tokio::time::Instant::now() + duration;
    while let Ok(Ok(event)) = tokio::time::timeout_at(end, events.recv_async()).await {
        match event {
            ServiceEvent::ServiceResolved(info) => {
                let Some(hostname) = dns_name(info.get_hostname()) else {
                    continue;
                };
                if expected.is_some_and(|name| name != hostname)
                    || info.get_property_val_str("v") != Some("1")
                    || info.get_port() == 0
                    || (instances.len() == MAX_INSTANCES
                        && !instances.contains_key(info.get_fullname()))
                {
                    continue;
                }
                let addresses: BTreeSet<_> = info
                    .get_addresses_v4()
                    .into_iter()
                    .filter(|ip| ip.is_private())
                    .take(MAX_ADDRESSES)
                    .map(|ip| Endpoint {
                        hostname: hostname.clone(),
                        address: SocketAddrV4::new(ip, info.get_port()),
                    })
                    .collect();
                instances.insert(info.get_fullname().to_owned(), addresses);
            }
            ServiceEvent::ServiceRemoved(_, name) => {
                instances.remove(&name);
            }
            _ => (),
        }
    }
    Ok(instances
        .into_values()
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

#[test]
fn accepts_only_local_dns_names() {
    assert_eq!(dns_name("LAB.local.").as_deref(), Some("lab.local"));
    for invalid in [
        "lab.home.arpa",
        ".local",
        "lab-.local.",
        "foo..local",
        "foo/local",
        "x\n.local",
    ] {
        assert!(dns_name(invalid).is_none());
    }
}
