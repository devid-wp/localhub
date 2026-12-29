use localhub_core::Error;
use reqwest::{Certificate, Client, Url};
use std::{net::IpAddr, time::Duration};

pub async fn tls(origin: &str, ca: &[u8]) -> Result<Client, Error> {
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
    let port = url.port_or_known_default().ok_or("missing port")?;
    let addr = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await??
    .find(|a| matches!(a.ip(),IpAddr::V4(ip) if ip.is_private() || ip.is_loopback()))
    .ok_or("expected a private IPv4 or loopback destination")?;
    Ok(Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .resolve(host, addr)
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
    let ca = std::fs::read(prompt("Path to trusted ca.der")?)?;
    let expected = prompt("CA SHA-256 from the hub console")?;
    if fingerprint(&ca) != expected.to_ascii_lowercase() {
        return Err("CA fingerprint mismatch".into());
    }
    let client = tls(&origin, &ca).await?;
    let code = if io::stdin().is_terminal() {
        rpassword::prompt_password("Pairing code (hidden) ")?
    } else {
        prompt("Pairing code")?
    };
    if code.len() != 64 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid code format".into());
    }
    let response = client
        .post(format!("{origin}/api/v1/pair"))
        .json(&serde_json::json!({"device_id":device_id,"code":code}))
        .send()
        .await
        .map_err(|_| "HTTPS pairing failed. Check CA, address, SAN and connectivity")?;
    if !response.status().is_success() {
        return Err(format!("pairing rejected (HTTP {})", response.status().as_u16()).into());
    }
    let token = response.text().await?;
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
