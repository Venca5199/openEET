//! Cashier certificate: loading errors, expiry, and the register echo test
//! with an expired certificate (status 995).

use std::sync::{Arc, Mutex};

use openssl::asn1::Asn1Time;
use openssl::bn::BigNum;
use openssl::hash::MessageDigest;
use openssl::pkcs12::Pkcs12;
use openssl::pkey::PKey;
use openssl::rsa::Rsa;
use openssl::x509::{X509, X509NameBuilder};

use openeet::cert::CashierCert;
use openeet::client::{PostResult, Transport};
use openeet::model::RegisterIdentity;
use openeet::quorion::{STATUS_CERT_EXPIRED, echo_for};
use openeet::service::EetService;
use openeet::spool::Spool;

/// A self-signed .p12 for CZ00000019 valid from `from_days` to `to_days` from now.
fn p12(from_days: i64, to_days: i64, password: &str) -> Vec<u8> {
    let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let mut name = X509NameBuilder::new().unwrap();
    name.append_entry_by_text("CN", "CZ00000019").unwrap();
    let name = name.build();
    let now = chrono::Utc::now().timestamp();
    let mut b = X509::builder().unwrap();
    b.set_version(2).unwrap();
    b.set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap()).unwrap();
    b.set_subject_name(&name).unwrap();
    b.set_issuer_name(&name).unwrap();
    b.set_pubkey(&key).unwrap();
    b.set_not_before(&Asn1Time::from_unix(now + from_days * 86400).unwrap()).unwrap();
    b.set_not_after(&Asn1Time::from_unix(now + to_days * 86400).unwrap()).unwrap();
    b.sign(&key, MessageDigest::sha256()).unwrap();
    let cert = b.build();
    Pkcs12::builder().name("test").pkey(&key).cert(&cert).build2(password).unwrap().to_der().unwrap()
}

#[derive(Clone, Default)]
struct Recorder {
    sent: Arc<Mutex<Vec<String>>>,
    answer: Arc<Mutex<Option<PostResult>>>,
}

impl Transport for Recorder {
    fn post(&self, xml: &str) -> PostResult {
        self.sent.lock().unwrap().push(xml.into());
        self.answer.lock().unwrap().clone().unwrap_or(PostResult::NoAnswer("no answer set".into()))
    }
}

fn service(cert: CashierCert, t: &Recorder) -> EetService {
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "L0001".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    EetService::new(identity, cert, Box::new(t.clone()), Spool::in_memory()).unwrap()
}

#[test]
fn wrong_password_is_a_clear_error() {
    let der = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/playground-CZ00000019.p12")).unwrap();
    let e = CashierCert::from_p12_der(&der, "wrong").err().unwrap().to_string();
    assert!(e.contains("wrong password"), "{e}");
}

#[test]
fn missing_or_broken_file_is_an_error() {
    let e = CashierCert::from_p12_file(std::path::Path::new("/nonexistent/cert.p12"), "x").err().unwrap();
    assert!(e.to_string().contains("/nonexistent/cert.p12"));
    assert!(CashierCert::from_p12_der(b"not a p12 file", "x").is_err());
}

#[test]
fn days_left_and_eic() {
    let c = CashierCert::from_p12_der(&p12(-1, 10, "pw"), "pw").unwrap();
    assert!((9..=10).contains(&c.days_left().unwrap()));
    assert_eq!(c.eic().as_deref(), Some("CZ00000019"));
    assert!(!c.not_after().is_empty());
    let c = CashierCert::from_p12_der(&p12(-400, -2, "pw"), "pw").unwrap();
    assert!(c.days_left().unwrap() < 0);
}

/// Echo test (6000 + TYPE) with an expired certificate: the register gets 995
/// "Certifikat vyprsel" at once, nothing is sent to EET.
#[test]
fn echo_with_expired_certificate_is_995() {
    let cert = CashierCert::from_p12_der(&p12(-400, -2, "pw"), "pw").unwrap();
    let t = Recorder::default();
    let e = echo_for(&service(cert, &t).check_setup());
    assert_eq!(e.status, STATUS_CERT_EXPIRED);
    assert_eq!(e.status, 995);
    assert_eq!(e.text, vec!["Certifikat vyprsel".to_string()]);
    assert!(t.sent.lock().unwrap().is_empty());
}

/// Echo test with a valid certificate sends ONE message in verification mode
/// (overeni="true", nothing recorded) and reports the server's result.
#[test]
fn echo_sends_one_verification_message() {
    let cert = CashierCert::from_p12_der(&p12(-1, 300, "pw"), "pw").unwrap();
    let t = Recorder::default();
    *t.answer.lock().unwrap() = Some(PostResult::Body(
        r#"<Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka/><Chyba kod="0" test="true">Datova zprava evidovane trzby v overovacim modu odeslani byla zpracovana</Chyba></Odpoved>"#.into(),
    ));
    let e = echo_for(&service(cert, &t).check_setup());
    assert_eq!(e.status, 0, "{e:?}");
    let sent = t.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("overeni=\"true\""));
    assert!(sent[0].contains("celk_trzba=\"1.00\""));
    assert!(sent[0].contains("porad_cis=\"ECHO"));
}

#[test]
fn echo_without_server_is_999() {
    let cert = CashierCert::from_p12_der(&p12(-1, 300, "pw"), "pw").unwrap();
    let t = Recorder::default();
    let e = echo_for(&service(cert, &t).check_setup());
    assert_eq!(e.status, 999);
    assert!(e.text[0].starts_with("EET server nedostupny"), "{:?}", e.text);
}
