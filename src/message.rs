//! Builds and signs the SOAP request for operation `OdeslaniTrzby`.
//!
//! Signing rules (interface spec v1.2, ch. "Podepisování"):
//! only `soap:Body` is signed, Exclusive XML Canonicalization 1.0,
//! SHA-256 digest, RSA-SHA256 signature, cashier certificate in a
//! WS-Security `BinarySecurityToken`. No Timestamp, no other headers.
//!
//! Rust has no mature XML-DSig library, so the message is generated
//! directly in its canonical form: the `Body` and `SignedInfo` elements
//! are written byte-for-byte as Exclusive C14N would output them, and
//! exactly those bytes are digested / signed and embedded in the envelope.
//! The tests check this against an independent C14N implementation.

use base64::Engine;
use openssl::hash::{MessageDigest, hash};
use openssl::sign::Signer;

use crate::cert::CashierCert;
use crate::error::Result;
use crate::model::{SaleData, format_datetime};

pub const NS_SOAP: &str = "http://schemas.xmlsoap.org/soap/envelope/";
pub const NS_EET: &str = "http://fs.gov.cz/eet/schema/v4";
pub const NS_WSSE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";
pub const NS_WSU: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd";
pub const NS_DS: &str = "http://www.w3.org/2000/09/xmldsig#";
pub const ALG_EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
pub const ALG_RSA_SHA256: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
pub const ALG_SHA256: &str = "http://www.w3.org/2001/04/xmlenc#sha256";
pub const X509V3: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-x509-token-profile-1.0#X509v3";
pub const BASE64BINARY: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary";
pub const SOAP_ACTION: &str = "http://fs.gov.cz/eet/OdeslaniTrzby";

/// Header part of the message (`Hlavicka`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// New random UUID v4 for every send attempt.
    pub uuid_zpravy: String,
    /// Send time, `YYYY-MM-DDThh:mm:ss±hh:mm`.
    pub dat_odesl: String,
    /// true only on the first attempt for a sale.
    pub prvni_zaslani: bool,
    /// true = verification mode (nothing is recorded, answer is error 0).
    pub overeni: bool,
}

/// A signed request ready to POST.
#[derive(Debug, Clone)]
pub struct SignedRequest {
    pub uuid_zpravy: String,
    pub xml: String,
}

/// Escapes text for an attribute value in canonical form (C14N 1.0 §2.3).
fn esc_attr(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '"' => o.push_str("&quot;"),
            '\t' => o.push_str("&#x9;"),
            '\n' => o.push_str("&#xA;"),
            '\r' => o.push_str("&#xD;"),
            c => o.push(c),
        }
    }
    o
}

/// Writes attributes sorted by name, as C14N requires for
/// attributes without a namespace.
fn attrs(mut list: Vec<(&str, String)>) -> String {
    list.sort_by(|a, b| a.0.cmp(b.0));
    list.iter()
        .map(|(k, v)| format!(" {k}=\"{}\"", esc_attr(v)))
        .collect()
}

/// The `soap:Body` element in Exclusive-C14N form.
pub fn canonical_body(body_id: &str, header: &Header, data: &SaleData) -> String {
    let mut h = vec![
        ("uuid_zpravy", header.uuid_zpravy.clone()),
        ("dat_odesl", header.dat_odesl.clone()),
        ("prvni_zaslani", header.prvni_zaslani.to_string()),
    ];
    if header.overeni {
        h.push(("overeni", "true".into()));
    }
    let mut d = vec![
        ("eic_popl", data.eic_popl.clone()),
        ("id_jednotky", data.id_jednotky.to_string()),
        ("id_pokl", data.id_pokl.clone()),
        ("porad_cis", data.porad_cis.clone()),
        ("dat_trzby", format_datetime(&data.dat_trzby)),
        ("celk_trzba", data.celk_trzba.to_string()),
    ];
    if let Some(e) = &data.eic_poverujiciho {
        d.push(("eic_poverujiciho", e.clone()));
    }
    if data.povereni_vice_popl {
        d.push(("povereni_vice_popl", "true".into()));
    }
    if let Some(a) = data.urceno_cerp_zuct {
        d.push(("urceno_cerp_zuct", a.to_string()));
    }
    if let Some(a) = data.cerp_zuct {
        d.push(("cerp_zuct", a.to_string()));
    }
    // Namespace declarations sorted by prefix (soapenv < wsu), then the
    // namespaced wsu:Id attribute. `v4` is first used on Trzba, so exclusive
    // C14N declares it there.
    format!(
        "<soapenv:Body xmlns:soapenv=\"{NS_SOAP}\" xmlns:wsu=\"{NS_WSU}\" wsu:Id=\"{body_id}\">\
<v4:Trzba xmlns:v4=\"{NS_EET}\">\
<v4:Hlavicka{h}></v4:Hlavicka>\
<v4:Data{d}></v4:Data>\
</v4:Trzba></soapenv:Body>",
        h = attrs(h),
        d = attrs(d),
    )
}

/// The `ds:SignedInfo` element in Exclusive-C14N form.
pub fn canonical_signed_info(body_id: &str, digest_b64: &str) -> String {
    format!(
        "<ds:SignedInfo xmlns:ds=\"{NS_DS}\">\
<ds:CanonicalizationMethod Algorithm=\"{ALG_EXC_C14N}\"></ds:CanonicalizationMethod>\
<ds:SignatureMethod Algorithm=\"{ALG_RSA_SHA256}\"></ds:SignatureMethod>\
<ds:Reference URI=\"#{body_id}\">\
<ds:Transforms><ds:Transform Algorithm=\"{ALG_EXC_C14N}\"></ds:Transform></ds:Transforms>\
<ds:DigestMethod Algorithm=\"{ALG_SHA256}\"></ds:DigestMethod>\
<ds:DigestValue>{digest_b64}</ds:DigestValue>\
</ds:Reference></ds:SignedInfo>"
    )
}

/// Builds the complete signed SOAP envelope.
pub fn build_signed_request(
    cert: &CashierCert,
    header: &Header,
    data: &SaleData,
) -> Result<SignedRequest> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let body_id = format!("id-{token}");
    let x509_id = format!("X509-{token}");

    let body = canonical_body(&body_id, header, data);
    let digest = b64.encode(hash(MessageDigest::sha256(), body.as_bytes())?);
    let signed_info = canonical_signed_info(&body_id, &digest);

    let mut signer = Signer::new(MessageDigest::sha256(), &cert.key)?;
    signer.update(signed_info.as_bytes())?;
    let signature = b64.encode(signer.sign_to_vec()?);
    let cert_b64 = cert.der_base64()?;

    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<soapenv:Envelope xmlns:soapenv=\"{NS_SOAP}\">\
<soapenv:Header>\
<wsse:Security xmlns:wsse=\"{NS_WSSE}\" xmlns:wsu=\"{NS_WSU}\">\
<wsse:BinarySecurityToken EncodingType=\"{BASE64BINARY}\" ValueType=\"{X509V3}\" wsu:Id=\"{x509_id}\">{cert_b64}</wsse:BinarySecurityToken>\
<ds:Signature xmlns:ds=\"{NS_DS}\" Id=\"SIG-{token}\">\
{signed_info}\
<ds:SignatureValue>{signature}</ds:SignatureValue>\
<ds:KeyInfo Id=\"KI-{token}\">\
<wsse:SecurityTokenReference wsu:Id=\"STR-{token}\">\
<wsse:Reference URI=\"#{x509_id}\" ValueType=\"{X509V3}\"/>\
</wsse:SecurityTokenReference>\
</ds:KeyInfo>\
</ds:Signature>\
</wsse:Security>\
</soapenv:Header>\
{body}\
</soapenv:Envelope>"
    );
    Ok(SignedRequest { uuid_zpravy: header.uuid_zpravy.clone(), xml })
}

/// New header for a send attempt.
pub fn new_header(first_attempt: bool, verification: bool) -> Header {
    Header {
        uuid_zpravy: uuid::Uuid::new_v4().to_string(),
        dat_odesl: crate::model::now_prague(),
        prvni_zaslani: first_attempt,
        overeni: verification,
    }
}
