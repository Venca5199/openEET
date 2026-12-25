//! Checks the signed request with the official Playground test certificate
//! (CA_EET-Playground-CZ00000019.p12 from CAEET_Playground_2026_v1.zip,
//! published on eet.gov.cz for all developers, password "aaaa1111").

use base64::Engine;
use chrono::NaiveDateTime;
use openssl::hash::{MessageDigest, hash};
use openssl::sign::Verifier;

use openeet::cert::CashierCert;
use openeet::message::{Header, build_signed_request, canonical_body};
use openeet::model::{Amount, RegisterIdentity, RegisterSale, SaleData};

pub fn test_cert() -> CashierCert {
    let der = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/playground-CZ00000019.p12"
    ))
    .unwrap();
    CashierCert::from_p12_der(&der, "aaaa1111").unwrap()
}

fn sample_data() -> SaleData {
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 303,
        id_pokl: "/5604/MA65".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    let sale = RegisterSale {
        porad_cis: "00/2224/SO57".into(),
        dat_trzby: NaiveDateTime::parse_from_str("2026-12-05 10:02:18", "%Y-%m-%d %H:%M:%S").unwrap(),
        celk_trzba: "188580".parse::<Amount>().unwrap(),
        id_pokl: None,
        urceno_cerp_zuct: Some("25".parse().unwrap()),
        cerp_zuct: Some("302".parse().unwrap()),
    };
    SaleData::new(&identity, &sale).unwrap()
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> &'a str {
    let a = s.find(start).expect(start);
    let b = s[a..].find(end).expect(end) + a + end.len();
    &s[a..b]
}

#[test]
fn certificate_loads() {
    let c = test_cert();
    assert_eq!(c.eic().as_deref(), Some("CZ00000019"));
}

#[test]
fn body_matches_official_sample_layout() {
    let header = Header {
        uuid_zpravy: "03965780-6457-4842-bd80-5f9195c0b8c8".into(),
        dat_odesl: "2026-07-01T09:02:18Z".parse().unwrap(),
        prvni_zaslani: true,
        overeni: false,
    };
    let mut data = sample_data();
    data.dat_trzby = "2026-07-01T09:02:18Z".parse().unwrap();
    let body = canonical_body("id-1", &header, &data);
    // Attribute order and values as in CZ00000019.eet.v4.req.xml (overeni="false" is omitted here).
    assert!(body.contains(
        "<v4:Hlavicka dat_odesl=\"2026-07-01T09:02:18Z\" prvni_zaslani=\"true\" uuid_zpravy=\"03965780-6457-4842-bd80-5f9195c0b8c8\"></v4:Hlavicka>"
    ));
    assert!(body.contains(
        "<v4:Data celk_trzba=\"188580.00\" cerp_zuct=\"302.00\" dat_trzby=\"2026-07-01T09:02:18+00:00\" eic_popl=\"CZ00000019\" id_jednotky=\"303\" id_pokl=\"/5604/MA65\" porad_cis=\"00/2224/SO57\" urceno_cerp_zuct=\"25.00\"></v4:Data>"
    ));
}

#[test]
fn signature_and_digest_verify() {
    let cert = test_cert();
    let header = Header {
        uuid_zpravy: uuid::Uuid::new_v4().to_string(),
        dat_odesl: "2026-12-05T10:02:19+01:00".into(),
        prvni_zaslani: true,
        overeni: true,
    };
    let req = build_signed_request(&cert, &header, &sample_data()).unwrap();
    assert_signed(&cert, &req.xml);
    assert!(req.xml.contains(" overeni=\"true\""));
}

/// The optional fields of the schema (eic_poverujiciho, povereni_vice_popl)
/// are inside the signed body, in canonical attribute order, and the
/// signature still verifies.
#[test]
fn optional_fields_are_signed_too() {
    let cert = test_cert();
    let mut data = sample_data();
    data.eic_poverujiciho = Some("CZ683555118".into());
    data.povereni_vice_popl = true;
    let header = Header {
        uuid_zpravy: uuid::Uuid::new_v4().to_string(),
        dat_odesl: "2026-12-05T10:02:19+01:00".into(),
        prvni_zaslani: false,
        overeni: false,
    };
    let req = build_signed_request(&cert, &header, &data).unwrap();
    assert_signed(&cert, &req.xml);
    let d = between(&req.xml, "<v4:Data", "</v4:Data>");
    // C14N: attributes sorted by name.
    let names: Vec<&str> = d.split('"').step_by(2).filter_map(|p| p.trim().rsplit(' ').next()).filter(|n| n.ends_with('=')).collect();
    assert!(names.len() >= 9, "{names:?}");
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "{d}");
    assert!(d.contains("eic_poverujiciho=\"CZ683555118\""));
    assert!(d.contains("povereni_vice_popl=\"true\""));
    assert!(req.xml.contains("prvni_zaslani=\"false\""));
    assert!(!req.xml.contains("overeni="));
}

/// Digest of the Body, RSA-SHA256 signature over SignedInfo, size and charset limits.
fn assert_signed(cert: &CashierCert, xml: &str) {
    let req_xml = xml;
    let b64 = base64::engine::general_purpose::STANDARD;

    // Digest of the Body element.
    let body = between(req_xml, "<soapenv:Body", "</soapenv:Body>");
    let digest = b64.encode(hash(MessageDigest::sha256(), body.as_bytes()).unwrap());
    let stated = between(req_xml, "<ds:DigestValue>", "</ds:DigestValue>");
    assert_eq!(stated, format!("<ds:DigestValue>{digest}</ds:DigestValue>"));

    // RSA-SHA256 signature over SignedInfo.
    let si = between(req_xml, "<ds:SignedInfo", "</ds:SignedInfo>");
    let sv = between(req_xml, "<ds:SignatureValue>", "</ds:SignatureValue>");
    let sv = &sv["<ds:SignatureValue>".len()..sv.len() - "</ds:SignatureValue>".len()];
    let sig = b64.decode(sv).unwrap();
    let pkey = cert.cert.public_key().unwrap();
    let mut v = Verifier::new(MessageDigest::sha256(), &pkey).unwrap();
    v.update(si.as_bytes()).unwrap();
    assert!(v.verify(&sig).unwrap());

    // Size limit 12 kB, ASCII only.
    assert!(req_xml.len() < 12 * 1024, "message is {} bytes", req_xml.len());
    assert!(req_xml.is_ascii());
}
