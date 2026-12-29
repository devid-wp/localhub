use localhub_core::Error;
use reqwest::{Certificate, Client, Url};
use std::{net::IpAddr, time::Duration};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

fn local(ip: IpAddr) -> bool {
    matches!(ip,IpAddr::V4(ip) if ip.is_private()||ip.is_loopback())
}
// Resolve on each new connection so starting offline is recoverable.
struct LanResolver;
impl Resolve for LanResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str().to_owned(), 0)).await?;
            Ok(Box::new(addresses.filter(|a| local(a.ip()))) as Addrs)
        })
    }
}

pub fn tls(origin: &str, ca: &[u8]) -> Result<Client, Error> {
    let url = Url::parse(origin).map_err(|_| "invalid HTTPS URL")?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || url.origin().ascii_serialization() != origin
    {
        return Err("expected an HTTPS origin like https://192.168.1.5:8788".into());
    }
    let host = url.host_str().ok_or("missing host")?;
    // Literal IPs bypass reqwest's DNS resolver.
    if host.starts_with('[')
        || host.parse::<IpAddr>().is_ok_and(|ip| !local(ip))
        || url.port() == Some(0)
    {
        return Err("expected a private IPv4 or loopback destination".into());
    }
    Ok(Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .dns_resolver(std::sync::Arc::new(LanResolver))
        .tls_built_in_root_certs(false)
        .add_root_certificate(Certificate::from_der(ca)?)
        .build()?)
}

use localhub_core::{atomic_write, fingerprint, private_dir};
use std::io::{self, IsTerminal};
use uuid::Uuid;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Enrollment {
    pub origin: String,
    pub ca: Vec<u8>,
    pub device_id: Uuid,
    pub token: String,
}
fn prompt(label: &str) -> Result<String, Error> {
    eprintln!("{label}");
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err("missing pairing input".into());
    }
    Ok(line.trim().to_string())
}
pub async fn pair(device_id: Uuid) -> Result<(), Error> {
    let path = private_dir("agent")?.join("enrollment.json");
    let origin = prompt("Hub HTTPS URL")?.trim_end_matches('/').to_owned();
    use std::io::Read;
    let mut ca = Vec::new();
    std::fs::File::open(prompt("Path to trusted ca.der")?)?
        .take(65537)
        .read_to_end(&mut ca)?;
    if ca.len() > 65536 {
        return Err("CA too large".into());
    }
    let expected = prompt("CA SHA-256 from the hub console")?;
    if fingerprint(&ca) != expected.to_ascii_lowercase() {
        return Err("CA fingerprint mismatch".into());
    }
    let client = tls(&origin, &ca)?;
    let code = if io::stdin().is_terminal() {
        rpassword::prompt_password("Pairing code (hidden) ")?
    } else {
        prompt("Pairing code")?
    };
    if code.len() != 64 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid code format".into());
    }
    let mut response = client
        .post(format!("{origin}/api/v1/pair"))
        .json(&serde_json::json!({"device_id":device_id,"code":code}))
        .send()
        .await
        .map_err(|_| "HTTPS pairing failed. Check CA, address, SAN and connectivity")?;
    if !response.status().is_success() {
        return Err(format!("pairing rejected (HTTP {})", response.status().as_u16()).into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 64 {
            return Err("oversized credential response".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let token = String::from_utf8(bytes).map_err(|_| "invalid credential encoding")?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid credential response".into());
    }
    atomic_write(
        &path,
        &serde_json::to_vec(&Enrollment {
            origin,
            ca,
            device_id,
            token,
        })?,
    )?;
    println!("Paired {device_id}");
    Ok(())
}

impl Enrollment {
    pub fn load(path: &std::path::Path, id: Uuid) -> Result<Self, Error> {
        let e: Self = serde_json::from_slice(&localhub_core::private_read(path)?)
            .map_err(|_| "malformed enrollment")?;
        if e.device_id != id
            || e.token.len() != 64
            || !e.token.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("invalid enrollment or mismatched device-id".into());
        }
        Ok(e)
    }
}

pub async fn relocate(id: Uuid) -> Result<(), Error> {
    let path = private_dir("agent")?.join("enrollment.json");
    let mut e = Enrollment::load(&path, id)?;
    let origin = prompt("New hub HTTPS URL")?
        .trim_end_matches('/')
        .to_string();
    let response = tls(&origin, &e.ca)?
        .head(format!("{origin}/api/v1/identity/{id}"))
        .bearer_auth(&e.token)
        .send()
        .await
        .map_err(|_| "TLS connection failed. Enrollment unchanged")?;
    if response.status() != reqwest::StatusCode::NO_CONTENT {
        return Err("device authorization failed. Enrollment unchanged".into());
    }
    e.origin = origin;
    atomic_write(&path, &serde_json::to_vec(&e)?)?;
    println!("Verified new address. Restart the agent.");
    Ok(())
}

#[test]
fn reject_unsafe_destinations() {
    for url in [
        "http://127.0.0.1",
        "https://0.0.0.0",
        "https://8.8.8.8",
        "https://[::1]",
        "https://user@localhost",
        "https://localhost/path",
    ] {
        assert!(tls(url, b"").is_err());
    }
}
