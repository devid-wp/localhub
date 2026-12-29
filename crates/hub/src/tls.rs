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
    fn generate(names: Vec<String>, existing: Option<Self>) -> Result<Self, Error> {
        let mut root = params(vec![], "LocalHub private CA")?;
        root.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        root.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let (key, ca) = match existing {
            Some(old) => (KeyPair::try_from(old.ca_key)?, old.ca),
            None => {
                let key = KeyPair::generate()?;
                let ca = root.self_signed(&key)?.der().to_vec();
                (key, ca)
            }
        };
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

#[derive(Clone, Copy, serde::Serialize)]
pub struct CertificateDates {
    pub ca_expires_unix: i64,
    pub server_expires_unix: i64,
}

fn expires(der: &[u8]) -> Result<i64, Error> {
    let (rest, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|_| "could not read TLS certificate validity")?;
    if !rest.is_empty() {
        return Err("trailing data in TLS identity certificate".into());
    }
    Ok(cert.validity().not_after.timestamp())
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Check,
    Serve,
    Reissue,
}
pub async fn configure(
    dir: &Path,
    addr: SocketAddrV4,
    mode: Mode,
) -> Result<(RustlsConfig, CertificateDates), Error> {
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
    let old = if path.try_exists()? {
        Some(
            serde_json::from_slice::<Identity>(&private_read(&path)?)
                .map_err(|_| "invalid TLS identity")?,
        )
    } else {
        None
    };
    let create = old.is_none() || mode == Mode::Reissue;
    let identity = match old {
        None if mode == Mode::Reissue => return Err("no existing TLS identity".into()),
        Some(old) if mode != Mode::Reissue => old,
        other => Identity::generate(names.clone(), other)?,
    };
    if names != identity.names {
        return Err(
            "LAN SANs changed. Stop the hub and run reissue with the new configuration".into(),
        );
    }
    use rustls::{
        RootCertStore,
        client::{WebPkiServerVerifier, danger::ServerCertVerifier},
        pki_types::{CertificateDer, ServerName, UnixTime},
    };
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(identity.ca.as_slice()))?;
    let config =
        RustlsConfig::from_der(vec![identity.server.clone()], identity.server_key.clone()).await?;
    let provider = rustls::crypto::CryptoProvider::get_default().ok_or("no TLS provider")?;
    let verifier =
        WebPkiServerVerifier::builder_with_provider(roots.into(), provider.clone()).build()?;
    for name in names {
        verifier.verify_server_cert(
            &CertificateDer::from(identity.server.as_slice()),
            &[],
            &ServerName::try_from(name)?,
            &[],
            UnixTime::now(),
        )?;
    }

    if mode != Mode::Check {
        if create {
            atomic_write(&path, &serde_json::to_vec(&identity)?)?
        }
        let ca_path = dir.join("ca.der");
        if !ca_path.try_exists()? || private_read(&ca_path)? != identity.ca {
            atomic_write(&ca_path, &identity.ca)?
        }
        eprintln!(
            "CA SHA-256  {}\nServer SHA-256  {}",
            fingerprint(&identity.ca),
            fingerprint(&identity.server)
        );
    }
    Ok((
        config,
        CertificateDates {
            ca_expires_unix: expires(&identity.ca)?,
            server_expires_unix: expires(&identity.server)?,
        },
    ))
}
