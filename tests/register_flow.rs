//! End to end without network: EET answer → openeet → lines sent to the
//! Quorion register. One test per kind of answer EET can give.

use std::sync::{Arc, Mutex};

use chrono::NaiveDateTime;

use openeet::cert::CashierCert;
use openeet::client::{PostResult, Transport};
use openeet::model::{RegisterIdentity, RegisterSale};
use openeet::quorion::{BoxInfo, WARNING_OFFLINE, echo_for, reply_for};
use openeet::service::{CashierWarning, EetService, Outcome};
use openeet::spool::{Spool, State};

const POK: &str = "0a1b2c3d-1111-4222-8333-444455556666-ff";

#[derive(Clone, Default)]
struct Script(Arc<Mutex<Vec<PostResult>>>);

impl Transport for Script {
    fn post(&self, _xml: &str) -> PostResult {
        self.0.lock().unwrap().remove(0)
    }
}

fn odpoved(inner: &str) -> PostResult {
    PostResult::Body(format!(
        r#"<S:Envelope xmlns:S="http://schemas.xmlsoap.org/soap/envelope/"><S:Body><Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka dat_prij="2026-12-11T10:00:01+01:00"/>{inner}</Odpoved></S:Body></S:Envelope>"#
    ))
}

fn confirmed(varovani: &str) -> PostResult {
    odpoved(&format!(r#"<Potvrzeni pok="{POK}" test="true"/>{varovani}"#))
}

fn chyba(code: i32, text: &str) -> PostResult {
    odpoved(&format!(r#"<Chyba kod="{code}" test="true">{text}</Chyba>"#))
}

fn info() -> BoxInfo {
    BoxInfo { release: "openeet".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None }
}

fn service(answers: Vec<PostResult>) -> EetService {
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "QMP2000".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    let der = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/playground-CZ00000019.p12")).unwrap();
    let cert = CashierCert::from_p12_der(&der, "aaaa1111").unwrap();
    EetService::new(identity, cert, Box::new(Script(Arc::new(Mutex::new(answers)))), Spool::in_memory()).unwrap()
}

/// Records one sale with the given EET answer(s); returns the outcome, the
/// lines the register gets, and the service (to look at the spool).
fn run(answers: Vec<PostResult>, sale: RegisterSale) -> (Outcome, Vec<String>, EetService) {
    let svc = service(answers);
    let outcome = svc.record(&sale);
    let lines = reply_for(&outcome, &info(), None);
    (outcome, lines, svc)
}

fn sale(n: &str) -> RegisterSale {
    RegisterSale {
        porad_cis: n.into(),
        dat_trzby: NaiveDateTime::parse_from_str("2026-12-11 10:00:00", "%Y-%m-%d %H:%M:%S").unwrap(),
        celk_trzba: "147.00".parse().unwrap(),
        id_pokl: None,
        urceno_cerp_zuct: None,
        cerp_zuct: None,
    }
}

fn has(lines: &[String], l: &str) -> bool {
    lines.iter().any(|x| x == l)
}

fn has_prefix(lines: &[String], p: &str) -> bool {
    lines.iter().any(|x| x.starts_with(p))
}

fn text(lines: &[String], from: u32) -> String {
    lines
        .iter()
        .filter(|l| l.get(..3).and_then(|t| t.parse::<u32>().ok()).is_some_and(|t| (from..from + 9).contains(&t)))
        .map(|l| &l[4..])
        .collect()
}

#[test]
fn confirmed_without_warning() {
    let (_, l, _) = run(vec![confirmed("")], sale("1"));
    assert!(has(&l, "001=0"));
    assert!(has(&l, &format!("002={POK}")));
    assert!(has(&l, "004=11"));
    assert!(!has_prefix(&l, "101="));
    assert_eq!(l.last().unwrap(), "999=");
}

/// Warning 1: DIČ in the message differs from the certificate. The sale is
/// recorded (POK), the cashier sees the warning, the sale is not blocked.
#[test]
fn warning_dic_not_matching_certificate() {
    let (o, l, svc) = run(
        vec![confirmed(r#"<Varovani kod_varov="1">DIC poplatnika v datove zprave se neshoduje s DIC v certifikatu</Varovani>"#)],
        sale("2"),
    );
    assert!(matches!(o, Outcome::Confirmed { ref warnings, .. } if warnings[0].code == 1));
    assert!(has(&l, "001=0"));
    assert!(has(&l, &format!("002={POK}")));
    assert!(has(&l, "101=1"));
    assert!(text(&l, 110).starts_with("EET varovani 1: DIC poplatnika"), "{l:?}");
    assert_eq!(svc.with_spool(|s| s.count(State::Pending)), 0);
}

/// Warning 6: id_jednotky does not look like an assigned premises number.
/// Two warnings at once: both texts, code of the first.
#[test]
fn warning_bad_id_jednotky_and_time() {
    let (_, l, _) = run(
        vec![confirmed(r#"<Varovani kod_varov="6"></Varovani><Varovani kod_varov="5">Datum a cas prijeti trzby je prilis v minulosti</Varovani>"#)],
        sale("3"),
    );
    assert!(has(&l, "001=0"));
    assert!(has(&l, "101=6"));
    let t = text(&l, 110);
    // Empty server text: openeet's own Czech meaning is shown.
    assert!(t.contains("EET varovani 6: neplatne cislo provozovny"), "{t}");
    assert!(t.contains("EET varovani 5: Datum a cas"), "{t}");
    // Warning text lines are at most 39 characters (register limit).
    assert!(l.iter().filter(|x| x.starts_with("11")).all(|x| x.len() <= 4 + 39));
}

/// Errors that reject the sale: the register gets 997 + text and blocks it.
#[test]
fn rejecting_errors_block_the_register() {
    for (code, msg) in [
        (2, "Kodovani XML neni platne"),
        (3, "Datova zprava evidovane trzby nebyla ve validnim formatu"),
        (4, "Neplatny podpis SOAP zpravy"),
        (6, "Neplatny DIC poplatnika"),
        (7, "Datova zprava je prilis velka"),
        // Code 0 only belongs to verification mode; in a normal send nothing was recorded.
        (0, "Datovou zpravu v overovacim modu se podarilo zpracovat"),
        // Codes the spec does not list (XSD allows -999..999): blocked, never lost.
        (5, "Neznama chyba"),
        (999, "Neznama chyba"),
        (-5, "Neznama chyba"),
    ] {
        let (o, l, svc) = run(vec![chyba(code, msg)], sale(&format!("E{code}")));
        assert!(matches!(o, Outcome::Rejected { code: c, .. } if c == code), "{code}: {o:?}");
        assert!(has(&l, "001=997"), "{code}: {l:?}");
        assert!(text(&l, 10).starts_with(&format!("EET chyba {code}: {msg}")), "{code}: {l:?}");
        assert!(!has_prefix(&l, "002="), "{code}");
        assert!(!has_prefix(&l, "101="), "{code}");
        assert_eq!(svc.with_spool(|s| s.count(State::Rejected)), 1, "{code}");
    }
}

/// Error without text: openeet's Czech meaning goes to the register.
#[test]
fn error_without_text_gets_czech_meaning() {
    let (_, l, _) = run(vec![chyba(4, "")], sale("5"));
    assert!(text(&l, 10).starts_with("EET chyba 4: neplatny podpis nebo certifikat"), "{l:?}");
}

/// SOAP Client fault (the request itself is wrong): blocked like an error.
#[test]
fn soap_client_fault_blocks() {
    let fault = PostResult::Body(
        r#"<S:Envelope xmlns:S="http://schemas.xmlsoap.org/soap/envelope/"><S:Body><S:Fault><faultcode>S:Client</faultcode><faultstring>Chybna zprava</faultstring></S:Fault></S:Body></S:Envelope>"#.into(),
    );
    let (_, l, _) = run(vec![fault], sale("6"));
    assert!(has(&l, "001=997"));
    assert!(text(&l, 10).contains("Chybna zprava"));
}

/// Temporary problems (-1, 8, timeout, garbage answer): the sale goes through
/// as offline (status 0, no FIK) and stays in the spool for resending.
#[test]
fn temporary_problems_go_offline() {
    for (name, answer) in [
        ("-1", chyba(-1, "Docasna technicka chyba zpracovani")),
        ("8", chyba(8, "Chyba zpracovani")),
        ("timeout", PostResult::NoAnswer("timeout".into())),
        ("http status", PostResult::NoAnswer("HTTP 503".into())),
        ("garbage", PostResult::Body("<html>502 Bad Gateway</html>".into())),
        ("empty body", PostResult::Body(String::new())),
        ("server fault", PostResult::Body(
            r#"<S:Envelope xmlns:S="http://schemas.xmlsoap.org/soap/envelope/"><S:Body><S:Fault><faultcode>S:Server</faultcode><faultstring>Internal error</faultstring></S:Fault></S:Body></S:Envelope>"#.into(),
        )),
        ("invalid POK", odpoved(r#"<Potvrzeni pok="nonsense" test="true"/>"#)),
        ("other uuid", PostResult::Body(format!(
            r#"<Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka uuid_zpravy="11111111-2222-4333-8444-555555555555"/><Potvrzeni pok="{POK}"/></Odpoved>"#
        ))),
    ] {
        let (o, l, svc) = run(vec![answer], sale(&format!("T{name}")));
        assert!(matches!(o, Outcome::Queued { .. }), "{name}: {o:?}");
        assert!(has(&l, "001=0"), "{name}");
        assert!(has(&l, "002="), "{name}");
        assert_eq!(svc.with_spool(|s| s.count(State::Pending)), 1, "{name}");
    }
}

/// Data from the register that cannot be sent (bad receipt number).
#[test]
fn invalid_register_data_blocks() {
    let (_, l, _) = run(vec![], sale("čí-7"));
    assert!(has(&l, "001=997"));
    assert!(text(&l, 10).starts_with("Chybna data:"));
}

/// Offline warning together with an EET warning: one 101 code (EET's), both texts.
#[test]
fn offline_warning_and_eet_warning_together() {
    let offline = CashierWarning::Offline { count: 2, oldest: chrono::Duration::hours(3) };
    let o = Outcome::Confirmed {
        pok: POK.into(),
        test: true,
        warnings: vec![openeet::response::Warning { code: 1, text: "DIC nesouhlasi".into() }],
    };
    let l = reply_for(&o, &info(), Some(&offline));
    assert!(has(&l, "101=1"));
    let t = text(&l, 110);
    assert!(t.contains("EET varovani 1: DIC nesouhlasi") && t.contains("EET OFFLINE"), "{t}");
    let l = reply_for(&Outcome::Queued { reason: "x".into() }, &info(), Some(&offline));
    assert!(has(&l, &format!("101={WARNING_OFFLINE}")));
}

/// Every warning code of the spec (1, 2, 4, 5, 6, 7) and unknown ones: the
/// sale is confirmed, the register gets 101 + text and does not block.
#[test]
fn every_warning_code_reaches_the_register() {
    for (code, meaning) in [
        (1, "DIC ve zprave nesouhlasi s certifikatem"),
        (2, "chybne DIC poverujiciho"),
        (4, "cas trzby je v budoucnosti"),
        (5, "cas trzby je prilis v minulosti"),
        (6, "neplatne cislo provozovny"),
        (7, "DIC poverujiciho je stejne jako DIC poplatnika"),
        (3, "nezname varovani"),
        (999, "nezname varovani"),
    ] {
        let v = format!(r#"<Varovani kod_varov="{code}"/>"#);
        let (o, l, _) = run(vec![confirmed(&v)], sale(&format!("W{code}")));
        assert!(matches!(o, Outcome::Confirmed { .. }), "{code}");
        assert!(has(&l, "001=0") && has(&l, &format!("002={POK}")), "{code}");
        assert!(has(&l, &format!("101={code}")), "{code}: {l:?}");
        assert!(text(&l, 110).starts_with(&format!("EET varovani {code}: {meaning}")), "{code}: {l:?}");
    }
}

/// Maximum 10 warnings with long texts: at most 9 lines of 39 characters.
#[test]
fn many_long_warnings_are_cut_to_register_limits() {
    let v: String = (1..=10).map(|_| format!(r#"<Varovani kod_varov="5">{}</Varovani>"#, "x".repeat(60))).collect();
    let (_, l, _) = run(vec![confirmed(&v)], sale("W10"));
    let lines: Vec<_> = l.iter().filter(|x| x.starts_with("11")).collect();
    assert_eq!(lines.len(), 9);
    assert!(lines.iter().all(|x| x.len() <= 4 + 39));
    assert_eq!(lines.last().unwrap()[..3].to_string(), "118");
}

/// An error that also carries warnings is still an error (blocked).
#[test]
fn error_with_warnings_is_blocked() {
    let (_, l, _) = run(vec![odpoved(r#"<Chyba kod="4">Neplatny podpis</Chyba><Varovani kod_varov="1"/>"#)], sale("EW"));
    assert!(has(&l, "001=997"));
    assert!(!has_prefix(&l, "101="));
}

/// Echo test (verification mode) for every kind of answer.
#[test]
fn echo_for_every_answer() {
    let echo = |answer: PostResult| echo_for(&service(vec![answer]).verify(&sale("ECHO")));
    let ok = echo(odpoved(r#"<Chyba kod="0">Datovou zpravu v overovacim modu se podarilo zpracovat</Chyba>"#));
    assert_eq!((ok.status, ok.text.len()), (0, 0));
    let w = echo(odpoved(r#"<Chyba kod="0">OK</Chyba><Varovani kod_varov="1"/>"#));
    assert_eq!(w.status, 1);
    assert!(w.text[0].starts_with("EET varovani 1: DIC ve zprave nesouhlasi"));
    let e = echo(chyba(4, "Neplatny podpis"));
    assert_eq!(e.status, 997);
    assert!(e.text[0].starts_with("EET chyba 4"));
    let t = echo(chyba(-1, "Docasna chyba"));
    assert_eq!(t.status, 997);
    let n = echo(PostResult::NoAnswer("https://pg.trzbyeet.gov.cz/eet/services/EETServiceSOAP/v4: timeout".into()));
    assert_eq!(n.status, 999);
    assert_eq!(n.text[0], "EET server nedostupny: timeout");
}
