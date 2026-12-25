//! openeet.toml: what is accepted, what is refused, and why it matters.

use std::path::Path;

use openeet::client::{PLAYGROUND_URL, PRODUCTION_URL};
use openeet::config::{Config, LinkKind};

const BASE: &str = r#"
eic_popl = "CZ00000019"
id_jednotky = 11
id_pokl = "L0001"
certificate = "cert.p12"
environment = "playground"
"#;

fn load(text: &str) -> Result<Config, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("openeet.toml");
    std::fs::write(&path, text).unwrap();
    Config::load(&path).map_err(|e| e.to_string())
}

/// BASE with one line replaced or added.
fn with(key: &str, line: &str) -> String {
    let mut out: Vec<&str> = BASE.lines().filter(|l| !l.starts_with(&format!("{key} "))).collect();
    out.push(line);
    out.join("\n")
}

fn without(key: &str) -> String {
    BASE.lines().filter(|l| !l.starts_with(&format!("{key} "))).collect::<Vec<_>>().join("\n")
}

/// The example shipped in the repo (and copied by the install script) must load.
#[test]
fn shipped_example_config_loads() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("openeet.example.toml");
    let c = Config::load(&path).unwrap();
    assert_eq!(c.environment.url(), PLAYGROUND_URL);
    assert!(c.certificate.exists(), "example points at the Playground test cert: {}", c.certificate.display());
    assert!(c.timeout_ms >= 2000);
}

#[test]
fn defaults_for_optional_lines() {
    let c = load(BASE).unwrap();
    assert_eq!(c.timeout_ms, 2000);
    assert_eq!(c.retry_interval_s, 60);
    assert_eq!(c.offline_warning_minutes, 60);
    assert_eq!(c.register_link, LinkKind::Line);
    assert_eq!(c.register_device, "/dev/ttyACM0");
    assert_eq!(c.register_baud, 38400);
    assert_eq!(c.eic_poverujiciho, None);
    assert!(!c.povereni_vice_popl);
}

/// Real sales must never go to the test server by accident (audit 2026-12-11).
#[test]
fn environment_line_is_required_and_checked() {
    let e = load(&without("environment")).unwrap_err();
    assert!(e.contains("environment"), "{e}");
    assert_eq!(load(&with("environment", r#"environment = "production""#)).unwrap().environment.url(), PRODUCTION_URL);
    for bad in ["prod", "Production", "http://trzbyeet.gov.cz/eet", ""] {
        let e = load(&with("environment", &format!("environment = \"{bad}\""))).unwrap_err();
        assert!(e.contains("environment must be"), "{bad}: {e}");
    }
    let own = "https://example.test/eet/services/EETServiceSOAP/v4";
    assert_eq!(load(&with("environment", &format!("environment = \"{own}\""))).unwrap().environment.url(), own);
}

/// A typo in a key name is an error, not a silently ignored line.
#[test]
fn unknown_or_misspelled_key_is_refused() {
    let e = load(&with("timout_ms", "timout_ms = 5000")).unwrap_err();
    assert!(e.contains("timout_ms"), "{e}");
}

#[test]
fn required_lines() {
    for key in ["eic_popl", "id_jednotky", "id_pokl", "certificate"] {
        assert!(load(&without(key)).is_err(), "{key} must be required");
    }
}

/// Values the EET schema would refuse are caught at start, not at the first sale.
#[test]
fn values_outside_the_schema_are_refused() {
    for (key, line) in [
        ("eic_popl", r#"eic_popl = "12345678""#),
        ("eic_popl", r#"eic_popl = "CZ1234""#),
        ("eic_poverujiciho", r#"eic_poverujiciho = "XX""#),
        ("id_pokl", r#"id_pokl = "pokladna č. 1""#),
        ("id_pokl", r#"id_pokl = "123456789012345678901""#),
        ("id_jednotky", "id_jednotky = 0"),
        ("id_jednotky", "id_jednotky = 1000000000"),
        ("timeout_ms", "timeout_ms = 1999"),
        ("register_link", r#"register_link = "serial""#),
    ] {
        assert!(load(&with(key, line)).is_err(), "{line} must be refused");
    }
    assert!(load(&with("eic_poverujiciho", r#"eic_poverujiciho = "CZ683555118""#)).is_ok());
    assert!(load(&with("id_pokl", r#"id_pokl = "/5604/MA65""#)).is_ok());
}

/// Relative paths are taken from the config file's folder, so the service
/// finds the certificate and spool whatever its working directory is.
#[test]
fn relative_paths_are_next_to_the_config_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("openeet.toml");
    std::fs::write(&path, with("spool_dir", r#"spool_dir = "spool""#)).unwrap();
    let c = Config::load(&path).unwrap();
    assert_eq!(c.certificate, dir.path().join("cert.p12"));
    assert_eq!(c.spool_dir, dir.path().join("spool"));

    std::fs::write(&path, with("spool_dir", r#"spool_dir = "/data/openeet/spool""#)).unwrap();
    assert_eq!(Config::load(&path).unwrap().spool_dir, Path::new("/data/openeet/spool"));
}

#[test]
fn missing_config_file_says_which() {
    let e = Config::load(Path::new("/nonexistent/openeet.toml")).unwrap_err().to_string();
    assert!(e.contains("/nonexistent/openeet.toml"), "{e}");
}

/// The RPi service passes the password in OPENEET_CERT_PASSWORD (from
/// /data/openeet/heslo); it wins over the line in the file. The only test in
/// this file that touches the environment.
#[test]
fn password_from_environment_wins() {
    let c = load(&with("certificate_password", r#"certificate_password = "from-file""#)).unwrap();
    let none = load(BASE).unwrap();
    // SAFETY: no other test in this binary reads or writes the environment.
    unsafe { std::env::remove_var("OPENEET_CERT_PASSWORD") };
    assert_eq!(c.password().unwrap(), "from-file");
    assert!(none.password().unwrap_err().to_string().contains("OPENEET_CERT_PASSWORD"));
    unsafe { std::env::set_var("OPENEET_CERT_PASSWORD", "from-env") };
    assert_eq!(c.password().unwrap(), "from-env");
    assert_eq!(none.password().unwrap(), "from-env");
    unsafe { std::env::remove_var("OPENEET_CERT_PASSWORD") };
}

#[test]
fn identity_comes_from_the_config() {
    let c = load(&with("eic_poverujiciho", r#"eic_poverujiciho = "CZ683555118""#)).unwrap();
    let i = c.identity();
    assert_eq!(i.eic_popl, "CZ00000019");
    assert_eq!(i.id_jednotky, 11);
    assert_eq!(i.id_pokl, "L0001");
    assert_eq!(i.eic_poverujiciho.as_deref(), Some("CZ683555118"));
}
