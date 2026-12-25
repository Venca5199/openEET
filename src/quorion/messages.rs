//! What the `NNN=value` lines mean, both ways. No I/O.

use chrono::NaiveDateTime;

use crate::error::{Error, Result};
use crate::model::{Amount, RegisterSale};
use crate::register::Event;
use crate::response::{Warning, warning_code_meaning};
use crate::service::{CashierWarning, Check, Outcome};

/// BKP filler: 40 hex digits in the BKP layout. EET 2.0 has no BKP, but the
/// register prints the line always, filled with zeros when 006 is missing.
const BKP_FILLER: &str = "00000000-00000000-00000000-00000000-00000000";

/// Status codes the register knows from the old box (manual: 991..999).
pub const STATUS_SERVER_ERROR: i32 = 997;
pub const STATUS_NO_SETTINGS: i32 = 996;
pub const STATUS_CERT_EXPIRED: i32 = 995;

/// Turns the request lines into a sale (or echo).
///
/// Used tags: 120 sale time, 150 total, 155 receipt number, 153 = repeated send.
/// VAT lines 121..129 are not needed by EET 2.0 and only logged.
pub fn parse_request(lines: &[String]) -> Result<Event> {
    let end = lines.last().map(String::as_str).unwrap_or("");
    let kind = end.trim_start_matches("999=").to_ascii_lowercase();
    if kind.contains("echo") || kind.contains("test") {
        return Ok(Event::Echo);
    }
    let get = |tag: &str| {
        lines
            .iter()
            .find_map(|l| l.strip_prefix(tag).and_then(|r| r.strip_prefix('=')))
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let time = get("120").ok_or_else(|| Error::Invalid("register sent no sale time (120)".into()))?;
    let dat_trzby = NaiveDateTime::parse_from_str(time, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M:%S"))
        .map_err(|_| Error::Invalid(format!("bad sale time '{time}'")))?;
    let total = get("150").ok_or_else(|| Error::Invalid("register sent no total (150)".into()))?;
    let celk_trzba: Amount = total.replace(' ', "").parse()?;
    let porad_cis = get("155")
        .ok_or_else(|| Error::Invalid("register sent no receipt number (155)".into()))?
        .to_string();
    Ok(Event::Sale(RegisterSale {
        porad_cis,
        dat_trzby,
        celk_trzba,
        id_pokl: None,
        urceno_cerp_zuct: None,
        cerp_zuct: None,
    }))
}

/// Result of the echo test (P-mode 6000 + TYPE), printed on the echo slip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EchoReply {
    /// 0 = everything works ("Echo OK").
    pub status: i32,
    /// Up to 9 lines printed when status ≠ 0.
    pub text: Vec<String>,
}

/// Fixed values the register prints on the echo slip and receipts.
#[derive(Debug, Clone)]
pub struct BoxInfo {
    /// Tag 000, printed after "Release:".
    pub release: String,
    /// Tag 005 (DIČ).
    pub eic: String,
    /// Evidence unit (premises) number: tag 004, printed after "Provozovna:".
    pub unit: String,
    /// Tag 007, printed on the receipt as "DIC POV:" (DIČ of the delegating
    /// taxpayer, `eic_poverujiciho`). Sent only when configured.
    pub delegating: Option<String>,
}

/// Splits a text into at most 9 register lines of 39 characters
/// (tags 010..018 for errors, 110..118 for warnings).
fn text_lines(text: &str, first_tag: u32) -> Vec<String> {
    let chars: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
    chars
        .chunks(39)
        .take(9)
        .enumerate()
        .map(|(i, c)| format!("{:03}={}", first_tag as usize + i, c.iter().collect::<String>()))
        .collect()
}

fn error_lines(text: &str) -> Vec<String> {
    text_lines(text, 10)
}

/// Tag 101 code for openeet's own warnings (EET's use their kod_varov 1..7).
/// The register shows the 110..118 text on the display, completes the sale and
/// marks the receipt (tested on the real register 2026-12-10).
pub const WARNING_OFFLINE: i32 = 90;

fn eet_warning(w: &Warning) -> String {
    let text = w.text.trim();
    format!("EET varovani {}: {}", w.code, if text.is_empty() { warning_code_meaning(w.code) } else { text })
}

/// Text for the cashier (Czech without diacritics, like EET's own texts).
pub fn warning_text(w: &CashierWarning) -> String {
    match w {
        CashierWarning::Storage => "EET: chyba ulozeni dat na RPi (datovy oddil). Zavolejte servis.".into(),
        CashierWarning::CorruptSales(n) => {
            format!("EET: {n} poskozenych zaznamu trzeb na RPi. Zavolejte servis.")
        }
        CashierWarning::Offline { count, oldest } => {
            let age = match oldest.num_hours() {
                0 => format!("{} min", oldest.num_minutes()),
                h => format!("{h} h"),
            };
            format!("EET OFFLINE: {count} neodeslanych, nejstarsi {age}. Zkontrolujte internet.")
        }
    }
}

/// Reply lines for a sale outcome. `warning` is shown to the cashier without
/// blocking the sale (only when the sale itself succeeds, status 0).
pub fn reply_for(outcome: &Outcome, info: &BoxInfo, warning: Option<&CashierWarning>) -> Vec<String> {
    let mut r = vec![format!("000={}", info.release)];
    match outcome {
        Outcome::Confirmed { pok, .. } => {
            r.push("001=0".into());
            r.push(format!("002={pok}"));
            r.push(format!("006={BKP_FILLER}"));
            r.push(format!("004={}", info.unit));
        }
        Outcome::Queued { reason } => {
            // Status 0 with empty FIK = "offline receipt" for the
            // register; openeet resends it within 48 h by itself.
            log::info!("quorion: telling the register the sale is offline ({reason})");
            r.push("001=0".into());
            r.push("002=".into());
            r.push(format!("006={BKP_FILLER}"));
            r.push(format!("004={}", info.unit));
        }
        Outcome::Rejected { code, text } => {
            r.push(format!("001={STATUS_SERVER_ERROR}"));
            r.extend(error_lines(&format!("EET chyba {code}: {text}")));
        }
        Outcome::Invalid { text } => {
            r.push(format!("001={STATUS_SERVER_ERROR}"));
            r.extend(error_lines(&format!("Chybna data: {text}")));
        }
    }
    // Non-blocking warnings (tag 101 + text in 110..118): EET's own warnings on
    // a confirmed sale, then openeet's offline warning.
    let mut code = None;
    let mut texts = Vec::new();
    if let Outcome::Confirmed { warnings, .. } = outcome {
        for w in warnings {
            code.get_or_insert(w.code);
            texts.push(eet_warning(w));
        }
    }
    if let Some(w) = warning
        && matches!(outcome, Outcome::Confirmed { .. } | Outcome::Queued { .. })
    {
        code.get_or_insert(WARNING_OFFLINE);
        texts.push(warning_text(w));
    }
    if let Some(c) = code {
        r.push(format!("101={c}"));
        r.extend(text_lines(&texts.join(" | "), 110));
    }
    r.push(format!("005={}", info.eic));
    if let Some(d) = &info.delegating {
        r.push(format!("007={d}"));
    }
    r.push("999=".into());
    r
}

/// Echo slip result from the verification-mode message (P-mode 6000 + TYPE).
/// EET warnings (e.g. DIČ does not match the certificate) make the echo fail
/// with the warning code and text, so a setup problem shows up at once.
pub fn echo_for(res: &Result<Check>) -> EchoReply {
    let warned = |warnings: &[Warning]| match warnings.first() {
        None => EchoReply { status: 0, text: vec![] },
        Some(w) => EchoReply {
            status: w.code,
            text: warnings.iter().map(eet_warning).collect(),
        },
    };
    match res {
        Ok(Check::Valid { warnings }) => warned(warnings),
        Ok(Check::NoAnswer { reason }) => {
            // Drop the URL, keep the cause (DNS, timeout, ...).
            let cause = reason.rsplit_once("/v4: ").map(|(_, c)| c).unwrap_or(reason);
            EchoReply { status: 999, text: vec![format!("EET server nedostupny: {cause}")] }
        }
        Ok(Check::Rejected { code, text }) => {
            EchoReply { status: STATUS_SERVER_ERROR, text: vec![format!("EET chyba {code}: {text}")] }
        }
        Ok(Check::CertificateExpired) => {
            EchoReply { status: STATUS_CERT_EXPIRED, text: vec!["Certifikat vyprsel".into()] }
        }
        Ok(Check::Invalid { text }) => EchoReply { status: STATUS_NO_SETTINGS, text: vec![text.clone()] },
        Err(e) => EchoReply { status: STATUS_SERVER_ERROR, text: vec![e.to_string()] },
    }
}

pub fn echo_lines(e: &EchoReply, info: &BoxInfo) -> Vec<String> {
    let mut r = vec![format!("000={}", info.release), format!("001={}", e.status)];
    if e.status != 0 {
        r.extend(error_lines(&e.text.join(" ")));
    }
    r.push(format!("005={}", info.eic));
    if let Some(d) = &info.delegating {
        r.push(format!("007={d}"));
    }
    r.push("999=".into());
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_sale_request() {
        let r = parse_request(&lines(&[
            "000=V1.00",
            "100=V1.10",
            "120=2027-01-09T10:15:00",
            "121=100.00;21.00;21.00",
            "150=121.00",
            "155=2224",
            "159=1234567890",
            "999=V1.10 receipt",
        ]))
        .unwrap();
        let Event::Sale(s) = r else { panic!() };
        assert_eq!(s.porad_cis, "2224");
        assert_eq!(s.celk_trzba.halere(), 12100);
        assert_eq!(s.dat_trzby.to_string(), "2027-01-09 10:15:00");
    }

    /// First real sale from a QMP 2000 (H4191024CZ, USB), 2026-12-10.
    #[test]
    fn parse_real_register_sale() {
        let r = parse_request(&lines(&[
            "000=V1.00",
            "100=V1.10",
            "120=2026-12-10T17:28:35",
            "121=21.00;121.49;25.51",
            "122=12.00;109.82;13.18",
            "150=270.00",
            "154=L0001",
            "155=136942",
            "159=01234567",
            "161=2026-12-10T17:28:35",
            "999=receipt",
        ]))
        .unwrap();
        let Event::Sale(s) = r else { panic!() };
        assert_eq!(s.porad_cis, "136942");
        assert_eq!(s.celk_trzba.halere(), 27000);
        assert_eq!(s.dat_trzby.to_string(), "2026-12-10 17:28:35");
        assert_eq!(parse_request(&lines(&["000=V1.00", "100=V1.10", "159=01234567", "999=echo"])).unwrap(), Event::Echo);
        // Storno of that sale, next receipt number.
        let r = parse_request(&lines(&[
            "000=V1.00",
            "100=V1.10",
            "120=2026-12-10T17:30:40",
            "121=21.00;-121.49;-25.51",
            "122=12.00;-109.82;-13.18",
            "150=-270.00",
            "154=L0001",
            "155=136943",
            "159=01234567",
            "161=2026-12-10T17:30:40",
            "999=receipt",
        ]))
        .unwrap();
        let Event::Sale(s) = r else { panic!() };
        assert_eq!(s.porad_cis, "136943");
        assert_eq!(s.celk_trzba.halere(), -27000);
    }

    #[test]
    fn parse_storno_and_echo() {
        let r = parse_request(&lines(&["120=2027-01-09T10:15:00", "150=-12,50", "155=7", "999= offline"])).unwrap();
        let Event::Sale(s) = r else { panic!() };
        assert_eq!(s.celk_trzba.halere(), -1250);
        assert_eq!(parse_request(&lines(&["000=V1.00", "999=V1.10 echo"])).unwrap(), Event::Echo);
        assert!(parse_request(&lines(&["150=1", "999= receipt"])).is_err());
    }

    #[test]
    fn reply_shapes() {
        let info = BoxInfo { release: "openeet".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None };
        let pok = "b3a09b52-7c87-4014-8496-4c7a53cf9e64-ff";
        let r = reply_for(&Outcome::Confirmed { pok: pok.into(), test: true, warnings: vec![] }, &info, None);
        assert!(r.contains(&format!("002={pok}")));
        assert_eq!(r.last().unwrap(), "999=");
        assert_eq!(pok.len(), 39);
        assert!(!r.iter().any(|l| l.starts_with("101=")));
        let r = reply_for(&Outcome::Rejected { code: 4, text: "x".repeat(100) }, &info, Some(&CashierWarning::Storage));
        assert!(r.contains(&"001=997".to_string()));
        assert!(r.iter().filter(|l| l.starts_with("01")).all(|l| l.len() <= 43));
        // A warning never goes with an error (the sale is blocked anyway).
        assert!(!r.iter().any(|l| l.starts_with("101=")));
        let r = reply_for(&Outcome::Queued { reason: "offline".into() }, &info, Some(&CashierWarning::Storage));
        assert!(r.contains(&format!("101={WARNING_OFFLINE}")));
        // Cut into register lines of 39 characters.
        assert!(r.contains(&"110=EET: chyba ulozeni dat na RPi (datovy o".to_string()));
        assert!(r.contains(&"111=ddil). Zavolejte servis.".to_string()));
    }

    #[test]
    fn offline_warning_says_how_many_and_how_old() {
        let w = |oldest| warning_text(&CashierWarning::Offline { count: 3, oldest });
        assert_eq!(w(chrono::Duration::minutes(59)), "EET OFFLINE: 3 neodeslanych, nejstarsi 59 min. Zkontrolujte internet.");
        assert_eq!(w(chrono::Duration::minutes(125)), "EET OFFLINE: 3 neodeslanych, nejstarsi 2 h. Zkontrolujte internet.");
    }
}
