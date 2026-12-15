//! Cashier certificate (.p12 from DIS+ / CA EET) loading.

use openssl::nid::Nid;
use openssl::pkcs12::Pkcs12;
use openssl::pkey::{PKey, Private};
use openssl::x509::X509;
use std::path::Path;

use crate::error::{Error, Result};

pub struct CashierCert {
    pub key: PKey<Private>,
    pub cert: X509,
}

impl CashierCert {
    pub fn from_p12_file(path: &Path, password: &str) -> Result<Self> {
        let der = std::fs::read(path)
            .map_err(|e| Error::Certificate(format!("cannot read {}: {e}", path.display())))?;
        Self::from_p12_der(&der, password)
    }

    pub fn from_p12_der(der: &[u8], password: &str) -> Result<Self> {
        let p12 = Pkcs12::from_der(der)?;
        let parsed = match p12.parse2(password) {
            Ok(p) => p,
            Err(first) => {
                // CA EET .p12 files use RC2-40 encryption, which OpenSSL 3
                // only supports through its "legacy" provider.
                load_legacy_provider();
                p12.parse2(password).map_err(|e| {
                    Error::Certificate(format!(
                        "cannot open .p12 (wrong password or OpenSSL legacy provider missing?): {e}; first try: {first}"
                    ))
                })?
            }
        };
        let key = parsed
            .pkey
            .ok_or_else(|| Error::Certificate(".p12 has no private key".into()))?;
        let cert = parsed
            .cert
            .ok_or_else(|| Error::Certificate(".p12 has no certificate".into()))?;
        Ok(CashierCert { key, cert })
    }

    /// The EIČ written in the certificate's CN.
    pub fn eic(&self) -> Option<String> {
        self.cert
            .subject_name()
            .entries_by_nid(Nid::COMMONNAME)
            .next()
            .and_then(|e| e.data().to_string().ok())
            .map(|s| s.to_string())
    }

    /// Certificate expiry as text, for status output.
    pub fn not_after(&self) -> String {
        self.cert.not_after().to_string()
    }

    /// Days left until the certificate expires (negative if expired).
    pub fn days_left(&self) -> Result<i32> {
        let now = openssl::asn1::Asn1Time::days_from_now(0)?;
        Ok(now.diff(self.cert.not_after())?.days)
    }

    pub fn der_base64(&self) -> Result<String> {
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.encode(self.cert.to_der()?))
    }
}

/// Loads OpenSSL's legacy provider once (keeps the default one active too).
fn load_legacy_provider() {
    use std::sync::OnceLock;
    static LEGACY: OnceLock<Option<openssl::provider::Provider>> = OnceLock::new();
    LEGACY.get_or_init(|| match openssl::provider::Provider::try_load(None, "legacy", true) {
        Ok(p) => Some(p),
        Err(e) => {
            log::warn!("cannot load OpenSSL legacy provider: {e}");
            None
        }
    });
}
