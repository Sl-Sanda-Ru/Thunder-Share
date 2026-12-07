//! Device identity: a long-lived self-signed certificate and its fingerprint.
//!
//! The device ID is the BLAKE3 hash of the DER certificate. Peers pin this ID when
//! they pair, and every later TLS handshake must present the same certificate.

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DeviceId(pub [u8; 32]);

impl DeviceId {
    pub fn of_cert(der: &[u8]) -> DeviceId {
        DeviceId(*blake3::hash(der).as_bytes())
    }
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
    pub fn from_hex(s: &str) -> Option<DeviceId> {
        let v = hex::decode(s.trim()).ok()?;
        Some(DeviceId(v.try_into().ok()?))
    }
    /// Short human-readable form, e.g. `3f2a-91c0-77de-0b14`.
    pub fn short(&self) -> String {
        let h = hex::encode(&self.0[..8]);
        format!("{}-{}-{}-{}", &h[0..4], &h[4..8], &h[8..12], &h[12..16])
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Dev({})", self.short())
    }
}
impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.short())
    }
}

/// Local identity: certificate + private key.
pub struct Identity {
    pub cert: CertificateDer<'static>,
    key_pkcs8: Vec<u8>,
    pub id: DeviceId,
}

impl Clone for Identity {
    fn clone(&self) -> Self {
        Identity { cert: self.cert.clone(), key_pkcs8: self.key_pkcs8.clone(), id: self.id }
    }
}

impl Identity {
    /// Generate a fresh ECDSA P-256 identity.
    pub fn generate() -> Result<Identity, rcgen::Error> {
        let key = rcgen::KeyPair::generate()?;
        let mut params = rcgen::CertificateParams::new(vec!["tshare.invalid".to_string()])?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(rcgen::DnType::CommonName, "thunder-share device");
        params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        params.not_after = rcgen::date_time_ymd(2124, 1, 1);
        let cert = params.self_signed(&key)?;
        let der = cert.der().clone();
        let id = DeviceId::of_cert(&der);
        Ok(Identity { cert: der, key_pkcs8: key.serialize_der(), id })
    }

    /// Load the identity from `dir`, creating it on first use.
    pub fn load_or_create(dir: &Path) -> std::io::Result<Identity> {
        let cp = dir.join("cert.der");
        let kp = dir.join("key.pk8");
        if let (Ok(c), Ok(k)) = (std::fs::read(&cp), std::fs::read(&kp)) {
            let cert = CertificateDer::from(c);
            let id = DeviceId::of_cert(&cert);
            return Ok(Identity { cert, key_pkcs8: k, id });
        }
        let ident = Identity::generate().map_err(|e| std::io::Error::other(e.to_string()))?;
        std::fs::create_dir_all(dir)?;
        crate::util::atomic_write(&kp, &ident.key_pkcs8, true)?;
        crate::util::atomic_write(&cp, &ident.cert, false)?;
        tracing::info!("generated new device identity {}", ident.id);
        Ok(ident)
    }

    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_pkcs8.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persist_and_reload() {
        let d = tempfile::tempdir().unwrap();
        let a = Identity::load_or_create(d.path()).unwrap();
        let b = Identity::load_or_create(d.path()).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(DeviceId::from_hex(&a.id.to_hex()), Some(a.id));
        assert_eq!(a.id.short().len(), 19);
        let c = Identity::generate().unwrap();
        assert_ne!(a.id, c.id);
    }
}
