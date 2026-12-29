//! Versioned pairing descriptor shared by the hub and viewer transport.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::digest::{SHA256, digest};
use std::net::{Ipv4Addr, SocketAddrV4};

pub const LIFETIME_SECS: u64 = 300;
pub const MAX_TEXT: usize = 1200;
const PREFIX: &str = "LHQ1:";
const HEADER: usize = 115;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    Format,
    Address,
    Expiry,
    Fingerprint,
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Format => "Invalid LocalHub QR payload",
            Self::Address => "Pairing QR requires a private IPv4 address and nonzero port",
            Self::Expiry => "Pairing QR expired or the clocks differ",
            Self::Fingerprint => "QR certificate does not match its fingerprint",
        })
    }
}
impl std::error::Error for Invalid {}

pub struct Pairing {
    pub address: SocketAddrV4,
    pub expires_at_ms: u64,
    pub code: String,
    pub ca: Vec<u8>,
}

impl Pairing {
    pub fn encode(&self, now: u64) -> Result<String, Invalid> {
        self.validate(now)?;
        let mut bytes = Vec::with_capacity(HEADER + self.ca.len());
        bytes.extend(self.expires_at_ms.to_be_bytes());
        bytes.extend(self.address.ip().octets());
        bytes.extend(self.address.port().to_be_bytes());
        bytes.extend(digest(&SHA256, &self.ca).as_ref());
        bytes.extend(self.code.as_bytes());
        bytes.extend(&self.ca);
        let text = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
        if text.len() > MAX_TEXT {
            return Err(Invalid::Format);
        }
        Ok(text)
    }

    pub fn decode(text: &str, now: u64) -> Result<Self, Invalid> {
        if text.len() > MAX_TEXT {
            return Err(Invalid::Format);
        }
        let data = text.strip_prefix(PREFIX).ok_or(Invalid::Format)?;
        let bytes = URL_SAFE_NO_PAD.decode(data).map_err(|_| Invalid::Format)?;
        if bytes.len() <= HEADER {
            return Err(Invalid::Format);
        }
        let result = Self {
            expires_at_ms: u64::from_be_bytes(bytes[..8].try_into().unwrap()),
            address: SocketAddrV4::new(
                Ipv4Addr::new(bytes[8], bytes[9], bytes[10], bytes[11]),
                u16::from_be_bytes([bytes[12], bytes[13]]),
            ),
            code: String::from_utf8(bytes[46..HEADER].to_vec()).map_err(|_| Invalid::Format)?,
            ca: bytes[HEADER..].to_vec(),
        };
        result.validate(now)?;
        if digest(&SHA256, &result.ca).as_ref() != &bytes[14..46] {
            return Err(Invalid::Fingerprint);
        }
        Ok(result)
    }

    pub fn validate(&self, now: u64) -> Result<(), Invalid> {
        if !self.address.ip().is_private() || self.address.port() == 0 {
            return Err(Invalid::Address);
        }
        if self.expires_at_ms <= now || self.expires_at_ms - now > (LIFETIME_SECS + 30) * 1000 {
            return Err(Invalid::Expiry);
        }
        let valid_code = self.code.strip_prefix("lhvc_").is_some_and(|secret| {
            secret.len() == 64 && secret.bytes().all(|c| c.is_ascii_hexdigit())
        });
        if !valid_code
            || self.ca.is_empty()
            || self.ca.len() > (MAX_TEXT - PREFIX.len()) * 3 / 4 - HEADER
        {
            return Err(Invalid::Format);
        }
        Ok(())
    }

    pub fn origin(&self) -> String {
        if self.address.port() == 443 {
            format!("https://{}", self.address.ip())
        } else {
            format!("https://{}", self.address)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejections() {
        let mut pairing = Pairing {
            address: "192.168.1.5:8788".parse().unwrap(),
            expires_at_ms: 10000,
            code: format!("lhvc_{}", "a".repeat(64)),
            ca: vec![1, 2, 3],
        };
        let text = pairing.encode(100).unwrap();
        let decoded = Pairing::decode(&text, 100).unwrap();
        assert_eq!(decoded.origin(), "https://192.168.1.5:8788");
        assert_eq!(decoded.ca, pairing.ca);
        assert_eq!(decoded.code, pairing.code);
        assert_eq!(decoded.expires_at_ms, pairing.expires_at_ms);
        assert_eq!(Pairing::decode(&text, 10000).err(), Some(Invalid::Expiry));
        assert_eq!(
            Pairing::decode("LHQ2:AAAA", 100).err(),
            Some(Invalid::Format)
        );
        assert_eq!(Pairing::decode("LHQ1:@@", 100).err(), Some(Invalid::Format));

        let mut bytes = URL_SAFE_NO_PAD
            .decode(text.strip_prefix(PREFIX).unwrap())
            .unwrap();
        bytes[HEADER] ^= 1;
        let mismatched = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
        assert_eq!(
            Pairing::decode(&mismatched, 100).err(),
            Some(Invalid::Fingerprint)
        );
        for address in ["127.0.0.1:8788", "8.8.8.8:8788", "10.0.0.1:0"] {
            pairing.address = address.parse().unwrap();
            assert_eq!(pairing.encode(100).err(), Some(Invalid::Address));
        }
        pairing.address = "10.0.0.1:443".parse().unwrap();
        assert_eq!(pairing.origin(), "https://10.0.0.1");
        pairing.expires_at_ms = 999999;
        assert_eq!(pairing.encode(100).err(), Some(Invalid::Expiry));
        pairing.expires_at_ms = 10000;
        pairing
            .ca
            .resize((MAX_TEXT - PREFIX.len()) * 3 / 4 - HEADER, 0);
        assert!(pairing.encode(100).unwrap().len() <= MAX_TEXT);
        pairing.ca.push(0);
        assert_eq!(pairing.encode(100).err(), Some(Invalid::Format));
        assert_eq!(
            Pairing::decode(&"A".repeat(MAX_TEXT + 1), 100).err(),
            Some(Invalid::Format)
        );
    }
}
