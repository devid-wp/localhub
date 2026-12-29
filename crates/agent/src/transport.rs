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
