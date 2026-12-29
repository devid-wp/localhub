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
    tls_at(origin, ca, None)
}

fn tls_at(origin: &str, ca: &[u8], ip: Option<std::net::Ipv4Addr>) -> Result<Client, Error> {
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
    let mut builder = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .dns_resolver(std::sync::Arc::new(LanResolver))
        .tls_built_in_root_certs(false)
        .add_root_certificate(Certificate::from_der(ca)?);
    if let Some(ip) = ip {
        if !ip.is_private() {
            return Err("discovery requires a private IPv4 candidate".into());
        }
        builder = builder.resolve(host, std::net::SocketAddr::from((ip, 0)));
    }
    Ok(builder.build()?)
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

impl Enrollment {
    async fn identity_at(&self, client: &Client, origin: &str) -> bool {
        client
            .head(format!("{origin}/api/v1/identity/{}", self.device_id))
            .bearer_auth(&self.token)
            .timeout(Duration::from_millis(1300))
            .send()
            .await
            .is_ok_and(|response| response.status() == reqwest::StatusCode::NO_CONTENT)
    }

    pub async fn discover(&self) -> Result<Option<(Client, String)>, Error> {
        let url = Url::parse(&self.origin)?;
        let Some(host) = url.host_str().and_then(localhub_core::discovery::dns_name) else {
            return Ok(None);
        };
        for endpoint in localhub_core::discovery::browse(Some(&host), Duration::from_millis(1400))
            .await?
            .into_iter()
            .take(4)
        {
            let origin = endpoint.origin();
            let client = tls_at(&origin, &self.ca, Some(*endpoint.address.ip()))?;
            if self.identity_at(&client, &origin).await {
                return Ok(Some((client, origin)));
            }
        }
        Ok(None)
    }

    pub async fn connection(&self) -> Result<(Client, String), Error> {
        let client = tls(&self.origin, &self.ca)?;
        if localhub_core::discovery::enabled()?
            && !self.identity_at(&client, &self.origin).await
            && let Ok(Some(discovered)) = self.discover().await
        {
            return Ok(discovered);
        }
        Ok((client, self.origin.clone()))
    }
}

pub async fn relocate(id: Uuid) -> Result<(), Error> {
    let path = private_dir("agent")?.join("enrollment.json");
    let mut e = Enrollment::load(&path, id)?;
    let origin = prompt("New hub HTTPS URL")?
        .trim_end_matches('/')
        .to_string();
    e.origin = origin;
    let (client, verified) = e.connection().await?;
    if !e.identity_at(&client, &verified).await {
        return Err("device authorization or TLS validation failed. Enrollment unchanged".into());
    }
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
