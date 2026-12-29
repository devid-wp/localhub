use axum_server::tls_rustls::RustlsConfig;
use localhub_core::{Error, atomic_write, fingerprint, private_read};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use std::{env, net::SocketAddrV4, path::Path};
use time::{Duration, OffsetDateTime};

#[derive(serde::Serialize, serde::Deserialize)]
struct Identity {
    ca: Vec<u8>,
    ca_key: Vec<u8>,
    server: Vec<u8>,
    server_key: Vec<u8>,
    names: Vec<String>,
}
fn params(names: Vec<String>, cn: &str) -> Result<CertificateParams, Error> {
    let mut p = CertificateParams::new(names)?;
    p.distinguished_name.push(DnType::CommonName, cn);
    let now = OffsetDateTime::now_utc();
    p.not_before = now - Duration::days(1);
    p.not_after = now + Duration::days(1825);
    Ok(p)
}
impl Identity {
    fn generate(names: Vec<String>) -> Result<Self, Error> {
        let mut root = params(vec![], "LocalHub private CA")?;
        root.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        root.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate()?;
        let ca = root.self_signed(&key)?.der().to_vec();
        let ca_key = key.serialize_der();
        let mut leaf = params(names.clone(), "LocalHub")?;
        leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let server_key = KeyPair::generate()?;
        let server = leaf
            .signed_by(&server_key, &Issuer::new(root, key))?
            .der()
            .to_vec();
        Ok(Self {
            ca,
            ca_key,
            server,
            server_key: server_key.serialize_der(),
            names,
        })
    }
}

pub async fn configure(dir: &Path, addr: SocketAddrV4) -> Result<RustlsConfig, Error> {
    if !(addr.ip().is_private() || addr.ip().is_loopback()) || addr.port() == 0 {
        return Err("LOCALHUB_LAN_ADDR requires a private IPv4 address and port".into());
    }
    let mut names = vec![addr.ip().to_string()];
    if let Some(name) = env::var_os("LOCALHUB_LAN_HOST") {
        let name = name.into_string().map_err(|_| "invalid hostname")?;
        if name.parse::<std::net::IpAddr>().is_ok()
            || !matches!(
                rustls::pki_types::ServerName::try_from(name.as_str()),
                Ok(rustls::pki_types::ServerName::DnsName(_))
            )
        {
            return Err("invalid LAN hostname".into());
        }
        names.push(name)
    }
    let path = dir.join("identity.json");
    let identity: Identity = if path.try_exists()? {
        serde_json::from_slice(&private_read(&path)?)?
    } else {
        let identity = Identity::generate(names.clone())?;
        atomic_write(&path, &serde_json::to_vec(&identity)?)?;
        identity
    };
    if names != identity.names {
        return Err(
            "LAN SANs changed. Restore original IP/hostname or rotate identity and re-pair".into(),
        );
    }
    atomic_write(&dir.join("ca.der"), &identity.ca)?;
    eprintln!(
        "CA SHA-256  {}\nServer SHA-256  {}",
        fingerprint(&identity.ca),
        fingerprint(&identity.server)
    );
    Ok(RustlsConfig::from_der(vec![identity.server], identity.server_key).await?)
}
