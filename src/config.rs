//! Configuration file (TOML).

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::client::{PLAYGROUND_URL, PRODUCTION_URL};
use crate::error::{Error, Result};
use crate::model::{RegisterIdentity, validate_eic, validate_ident};

/// Which EET server gets the sales.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum Environment {
    Playground,
    Production,
    /// Another https address (tests).
    Url(String),
}

impl Environment {
    pub fn url(&self) -> &str {
        match self {
            Environment::Playground => PLAYGROUND_URL,
            Environment::Production => PRODUCTION_URL,
            Environment::Url(u) => u,
        }
    }
}

impl TryFrom<String> for Environment {
    type Error = String;

    fn try_from(s: String) -> std::result::Result<Self, String> {
        match s.as_str() {
            "playground" => Ok(Environment::Playground),
            "production" => Ok(Environment::Production),
            u if u.starts_with("https://") => Ok(Environment::Url(s)),
            o => Err(format!("environment must be playground, production or an https URL, not '{o}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    /// QMP 2000 CZ, box protocol on a serial device.
    Quorion,
    /// Text protocol on stdin/stdout, for tests.
    #[default]
    Line,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Taxpayer EIČ (DIČ), e.g. "CZ12345678".
    pub eic_popl: String,
    /// Evidence unit number from DIS+.
    pub id_jednotky: u32,
    /// Cash register designation.
    pub id_pokl: String,
    #[serde(default)]
    pub eic_poverujiciho: Option<String>,
    #[serde(default)]
    pub povereni_vice_popl: bool,

    /// Path to the cashier certificate (.p12).
    pub certificate: PathBuf,
    /// Password of the .p12. Prefer the OPENEET_CERT_PASSWORD environment variable.
    #[serde(default)]
    pub certificate_password: Option<String>,

    /// "playground", "production", or a full URL. Required: a missing line
    /// must not silently send real sales to the test server.
    pub environment: Environment,
    /// Response time limit in milliseconds (law: at least 2000).
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// Directory for sales not confirmed yet (one small file per sale).
    /// Put it on a writable data partition when the system is read-only.
    #[serde(default = "default_spool")]
    pub spool_dir: PathBuf,
    /// Seconds between resend attempts for unconfirmed sales.
    #[serde(default = "default_retry")]
    pub retry_interval_s: u64,

    /// Warn the cashier (non-blocking) when an unsent sale is older than this
    /// many minutes; then at every payment until it is sent. 0 = never.
    #[serde(default = "default_offline_warning")]
    pub offline_warning_minutes: u64,

    /// How the register is connected: "quorion" or "line".
    #[serde(default)]
    pub register_link: LinkKind,
    /// Serial device of the register: USB = "/dev/ttyACM0", RS232 adapter = "/dev/ttyUSB0" or "/dev/serial0".
    /// A /dev/ttyACMn value also finds the register under another ttyACM number
    /// after a USB replug (see `quorion::open_register`).
    #[serde(default = "default_device")]
    pub register_device: String,
    /// Baud rate (the old EET box used 38400).
    #[serde(default = "default_baud")]
    pub register_baud: u32,
}

fn default_timeout() -> u64 {
    2000
}
fn default_spool() -> PathBuf {
    "spool".into()
}
fn default_retry() -> u64 {
    60
}
fn default_offline_warning() -> u64 {
    60
}
fn default_device() -> String {
    "/dev/ttyACM0".into()
}
fn default_baud() -> u32 {
    38400
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("cannot read {}: {e}", path.display())))?;
        let mut c: Config = toml::from_str(&text).map_err(|e| Error::Config(e.to_string()))?;
        // Relative paths are relative to the config file.
        let base = path.parent().unwrap_or(Path::new("."));
        if c.certificate.is_relative() {
            c.certificate = base.join(&c.certificate);
        }
        if c.spool_dir.is_relative() {
            c.spool_dir = base.join(&c.spool_dir);
        }
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        validate_eic(&self.eic_popl, "eic_popl").map_err(|e| Error::Config(e.to_string()))?;
        if let Some(e) = &self.eic_poverujiciho {
            validate_eic(e, "eic_poverujiciho").map_err(|e| Error::Config(e.to_string()))?;
        }
        validate_ident(&self.id_pokl, 20, "id_pokl").map_err(|e| Error::Config(e.to_string()))?;
        if !(1..=999_999_999).contains(&self.id_jednotky) {
            return Err(Error::Config("id_jednotky must be 1–999999999".into()));
        }
        if self.timeout_ms < 2000 {
            return Err(Error::Config("timeout_ms must be at least 2000 (§ 19 ZoET)".into()));
        }
        Ok(())
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    pub fn password(&self) -> Result<String> {
        if let Ok(p) = std::env::var("OPENEET_CERT_PASSWORD") {
            return Ok(p);
        }
        self.certificate_password.clone().ok_or_else(|| {
            Error::Config("set OPENEET_CERT_PASSWORD or certificate_password".into())
        })
    }

    pub fn identity(&self) -> RegisterIdentity {
        RegisterIdentity {
            eic_popl: self.eic_popl.clone(),
            id_jednotky: self.id_jednotky,
            id_pokl: self.id_pokl.clone(),
            eic_poverujiciho: self.eic_poverujiciho.clone(),
            povereni_vice_popl: self.povereni_vice_popl,
        }
    }
}
