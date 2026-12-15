//! Parses the `Odpoved` answer (or a SOAP Fault).

use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub code: i32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Sale recorded. `test` is true on the Playground (POK not valid).
    Confirmed {
        uuid_zpravy: Option<String>,
        pok: String,
        dat_prij: Option<String>,
        test: bool,
        warnings: Vec<Warning>,
    },
    /// Rejected, or (code 0) verification-mode success.
    Error {
        uuid_zpravy: Option<String>,
        code: i32,
        text: String,
        test: bool,
        warnings: Vec<Warning>,
    },
    /// SOAP Fault. `server` = faultcode Server (problem on their side, worth
    /// resending); otherwise Client (the request itself is wrong).
    Fault { text: String, server: bool },
}

/// Error codes from interface spec v1.2 (Czech without diacritics: shown on the register).
pub fn error_code_meaning(code: i32) -> &'static str {
    match code {
        -1 => "docasna technicka chyba, odeslat znovu",
        0 => "overovaci rezim: zprava je v poradku (nic nezaevidovano)",
        2 => "chybne kodovani XML (musi byt UTF-8)",
        3 => "zprava neodpovida XML schematu",
        4 => "neplatny podpis nebo certifikat",
        6 => "neplatne DIC poplatnika",
        7 => "zprava je vetsi nez 12 kB",
        8 => "technicka nebo datova chyba",
        _ => "neznamy kod chyby",
    }
}

/// Warning codes from interface spec v1.2 (Czech without diacritics: shown on the register).
pub fn warning_code_meaning(code: i32) -> &'static str {
    match code {
        1 => "DIC ve zprave nesouhlasi s certifikatem",
        2 => "chybne DIC poverujiciho",
        4 => "cas trzby je v budoucnosti",
        5 => "cas trzby je prilis v minulosti",
        6 => "neplatne cislo provozovny (id_jednotky)",
        7 => "DIC poverujiciho je stejne jako DIC poplatnika",
        _ => "nezname varovani",
    }
}

fn attr(e: &BytesStart, name: &str) -> Result<Option<String>> {
    for a in e.attributes() {
        let a = a.map_err(|x| Error::Response(x.to_string()))?;
        if a.key.local_name().as_ref() == name {
            let v = a
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map_err(|x| Error::Response(x.to_string()))?;
            return Ok(Some(v.into_owned()));
        }
    }
    Ok(None)
}

/// POK as in the XSD: UUID v4 + "-" + 2 hex digits, 39 characters.
pub fn is_valid_pok(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() == 39
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 | 36 => *c == b'-',
            14 => *c == b'4',
            19 => matches!(c, b'8' | b'9' | b'a' | b'b' | b'A' | b'B'),
            _ => c.is_ascii_hexdigit(),
        })
}

fn truthy(v: Option<String>) -> bool {
    matches!(v.as_deref(), Some("true") | Some("1"))
}

#[derive(PartialEq)]
enum TextTarget {
    None,
    Chyba,
    Warning,
    Fault,
    FaultCode,
}

pub fn parse_reply(xml: &str) -> Result<Reply> {
    let mut r = Reader::from_str(xml);
    let mut uuid = None;
    let mut dat_prij = None;
    let mut pok = None;
    let mut test = false;
    let mut chyba: Option<(i32, String)> = None;
    let mut warnings: Vec<Warning> = Vec::new();
    let mut fault: Option<String> = None;
    let mut faultcode = String::new();
    let mut target = TextTarget::None;
    let mut in_odpoved = false;

    loop {
        let ev = r.read_event().map_err(|e| Error::Response(e.to_string()))?;
        let (start, is_empty) = match &ev {
            Event::Start(e) => (Some(e.clone()), false),
            Event::Empty(e) => (Some(e.clone()), true),
            _ => (None, false),
        };
        if let Some(e) = start {
            let name = e.local_name();
            match name.as_ref() {
                "Odpoved" => in_odpoved = true,
                "Hlavicka" if in_odpoved => {
                    uuid = attr(&e, "uuid_zpravy")?;
                    dat_prij = attr(&e, "dat_prij")?;
                }
                "Potvrzeni" => {
                    pok = attr(&e, "pok")?;
                    test = truthy(attr(&e, "test")?);
                }
                "Chyba" => {
                    let code = attr(&e, "kod")?
                        .and_then(|k| k.trim().parse().ok())
                        .ok_or_else(|| Error::Response("Chyba without valid kod".into()))?;
                    test = truthy(attr(&e, "test")?);
                    chyba = Some((code, String::new()));
                    if !is_empty {
                        target = TextTarget::Chyba;
                    }
                }
                "Varovani" => {
                    let code = attr(&e, "kod_varov")?
                        .and_then(|k| k.trim().parse().ok())
                        .unwrap_or(0);
                    warnings.push(Warning { code, text: String::new() });
                    if !is_empty {
                        target = TextTarget::Warning;
                    }
                }
                "faultcode" => target = TextTarget::FaultCode,
                "faultstring" => {
                    fault = Some(String::new());
                    target = TextTarget::Fault;
                }
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Text(t) => {
                let s = t.xml10_content();
                match target {
                    TextTarget::Chyba => chyba.as_mut().unwrap().1.push_str(&s),
                    TextTarget::Warning => warnings.last_mut().unwrap().text.push_str(&s),
                    TextTarget::Fault => fault.as_mut().unwrap().push_str(&s),
                    TextTarget::FaultCode => faultcode.push_str(&s),
                    TextTarget::None => {}
                }
            }
            Event::GeneralRef(g) => {
                // Entity references such as &amp; inside text.
                let s = format!("&{};", &*g);
                let s = quick_xml::escape::unescape(&s)
                    .map(|c| c.into_owned())
                    .unwrap_or(s);
                match target {
                    TextTarget::Chyba => chyba.as_mut().unwrap().1.push_str(&s),
                    TextTarget::Warning => warnings.last_mut().unwrap().text.push_str(&s),
                    TextTarget::Fault => fault.as_mut().unwrap().push_str(&s),
                    TextTarget::FaultCode => faultcode.push_str(&s),
                    TextTarget::None => {}
                }
            }
            Event::End(_) => target = TextTarget::None,
            Event::Eof => break,
            _ => {}
        }
    }

    if let Some(pok) = pok {
        if !is_valid_pok(&pok) {
            return Err(Error::Response(format!("invalid POK '{pok}'")));
        }
        return Ok(Reply::Confirmed { uuid_zpravy: uuid, pok, dat_prij, test, warnings });
    }
    if let Some((code, text)) = chyba {
        return Ok(Reply::Error {
            uuid_zpravy: uuid,
            code,
            text: text.trim().to_string(),
            test,
            warnings,
        });
    }
    if let Some(text) = fault {
        let server = faultcode.trim().rsplit(':').next().unwrap_or("").starts_with("Server");
        return Ok(Reply::Fault { text: text.trim().to_string(), server });
    }
    Err(Error::Response("no Potvrzeni, Chyba or Fault in the answer".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_with_warning() {
        let xml = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Header/><soapenv:Body><eet:Odpoved xmlns:eet="http://fs.gov.cz/eet/schema/v4"><eet:Hlavicka uuid_zpravy="03965780-6457-4842-bd80-5f9195c0b8c8" dat_prij="2026-12-05T17:00:01+01:00"/><eet:Potvrzeni pok="0a1b2c3d-1111-4222-8333-444455556666-ff" test="true"/><eet:Varovani kod_varov="5">Datum a cas prijeti trzby je prilis v minulosti</eet:Varovani></eet:Odpoved></soapenv:Body></soapenv:Envelope>"#;
        match parse_reply(xml).unwrap() {
            Reply::Confirmed { pok, test, warnings, uuid_zpravy, .. } => {
                assert_eq!(pok, "0a1b2c3d-1111-4222-8333-444455556666-ff");
                assert!(test);
                assert_eq!(uuid_zpravy.as_deref(), Some("03965780-6457-4842-bd80-5f9195c0b8c8"));
                assert_eq!(warnings.len(), 1);
                assert_eq!(warnings[0].code, 5);
                assert!(warnings[0].text.starts_with("Datum"));
            }
            r => panic!("unexpected {r:?}"),
        }
    }

    #[test]
    fn error_reply() {
        let xml = r#"<S:Envelope xmlns:S="http://schemas.xmlsoap.org/soap/envelope/"><S:Body><Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka dat_odmit="2026-12-05T17:00:01+01:00"/><Chyba kod="4" test="true">Neplatny podpis SOAP zpravy</Chyba></Odpoved></S:Body></S:Envelope>"#;
        assert_eq!(
            parse_reply(xml).unwrap(),
            Reply::Error {
                uuid_zpravy: None,
                code: 4,
                text: "Neplatny podpis SOAP zpravy".into(),
                test: true,
                warnings: vec![]
            }
        );
    }

    #[test]
    fn verification_ok_is_code_zero() {
        let xml = r#"<Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka/><Chyba kod="0">Datovou zpravu evidovane trzby v overovacim modu se podarilo zpracovat</Chyba></Odpoved>"#;
        assert!(matches!(parse_reply(xml).unwrap(), Reply::Error { code: 0, .. }));
    }

    #[test]
    fn soap_fault() {
        let xml = r#"<S:Envelope xmlns:S="http://schemas.xmlsoap.org/soap/envelope/"><S:Body><S:Fault><faultcode>S:Client</faultcode><faultstring>bad &amp; wrong</faultstring></S:Fault></S:Body></S:Envelope>"#;
        assert_eq!(parse_reply(xml).unwrap(), Reply::Fault { text: "bad & wrong".into(), server: false });
        let xml = xml.replace("S:Client", "soap:Server");
        assert!(matches!(parse_reply(&xml).unwrap(), Reply::Fault { server: true, .. }));
    }

    /// Real Playground answer from 5 Dec 2026 (certificate shortened).
    #[test]
    fn real_playground_answer() {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<soapenv:Envelope xmlns:eet=\"http://fs.gov.cz/eet/schema/v4\" xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\" xmlns:wsu=\"http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd\" xmlns:wsse=\"http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd\" xmlns:soapenv=\"http://schemas.xmlsoap.org/soap/envelope/\"><soapenv:Header><wsse:Security soapenv:mustUnderstand=\"1\"><wsse:BinarySecurityToken wsu:Id=\"SecurityToken-1\">MIIH</wsse:BinarySecurityToken><Signature xmlns=\"http://www.w3.org/2000/09/xmldsig#\">\n<SignedInfo>\n  <CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/>\n</SignedInfo>\n    <SignatureValue>QvXP</SignatureValue></Signature></wsse:Security></soapenv:Header><soapenv:Body wsu:Id=\"Body-b95e805a\"><eet:Odpoved><eet:Hlavicka uuid_zpravy=\"fe2ba769-7fc3-4790-a94a-f727d7bbd7be\" dat_prij=\"2026-12-05T17:13:16+01:00\"/><eet:Potvrzeni pok=\"0f72f943-a5a2-403d-b549-986a62bc6a5e-ff\" test=\"true\"/></eet:Odpoved></soapenv:Body></soapenv:Envelope>";
        assert_eq!(
            parse_reply(xml).unwrap(),
            Reply::Confirmed {
                uuid_zpravy: Some("fe2ba769-7fc3-4790-a94a-f727d7bbd7be".into()),
                pok: "0f72f943-a5a2-403d-b549-986a62bc6a5e-ff".into(),
                dat_prij: Some("2026-12-05T17:13:16+01:00".into()),
                test: true,
                warnings: vec![],
            }
        );
    }
}
