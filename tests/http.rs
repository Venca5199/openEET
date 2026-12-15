//! The real HTTP connection (src/client.rs) against a local mock EET server.
//!
//! Every other test uses a fake transport, so these are the only tests of what
//! actually goes over the wire: the request as the WSDL wants it (POST,
//! SOAPAction, text/xml), how HTTP statuses and broken connections end up
//! (answer / SOAP fault / resend later), the 2 s response limit (§ 19 ZoET),
//! and a fresh connection for every send (the RPi fix of 2026-12-15).
//!
//! The mock speaks plain HTTP on 127.0.0.1; TLS itself is not tested here
//! (the real endpoints are https, checked by hand against the Playground).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;

use openeet::cert::CashierCert;
use openeet::client::{HttpTransport, PostResult, Transport};
use openeet::model::{RegisterIdentity, RegisterSale};
use openeet::service::{EetService, Outcome};
use openeet::spool::{Spool, State};

const PATH: &str = "/eet/services/EETServiceSOAP/v4";
const POK: &str = "0a1b2c3d-1111-4222-8333-444455556666-ff";

/// One HTTP request as the mock server saw it.
#[derive(Debug, Clone)]
struct Seen {
    request_line: String,
    headers: Vec<(String, String)>,
    body: String,
    connection: usize,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// What the mock does with a request.
enum Answer {
    /// HTTP status + body, after a delay. The connection is kept open
    /// (keep-alive), so a client that reuses connections would be noticed.
    Http { status: u16, body: String, delay: Duration },
    /// Read the request, then close the socket without a word.
    Close,
    /// Something that is not HTTP at all.
    Garbage,
}

type Handler = dyn Fn(&Seen) -> Answer + Send + Sync;

struct MockEet {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    connections: Arc<AtomicUsize>,
}

impl MockEet {
    fn start(handler: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}{PATH}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let handler: Arc<Handler> = Arc::new(handler);
        let (s, c) = (seen.clone(), connections.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let id = c.fetch_add(1, Ordering::SeqCst) + 1;
                let (s, h) = (s.clone(), handler.clone());
                std::thread::spawn(move || serve(stream, id, &s, &*h));
            }
        });
        MockEet { url, seen, connections }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, id: usize, seen: &Mutex<Vec<Seen>>, handler: &Handler) {
    let mut w = stream.try_clone().unwrap();
    let mut r = BufReader::new(stream);
    loop {
        let mut request_line = String::new();
        if r.read_line(&mut request_line).unwrap_or(0) == 0 {
            return; // client closed the connection
        }
        let mut headers = Vec::new();
        loop {
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            let l = l.trim_end();
            if l.is_empty() {
                break;
            }
            let (n, v) = l.split_once(':').unwrap();
            headers.push((n.trim().to_string(), v.trim().to_string()));
        }
        let len: usize = headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
            .map(|(_, v)| v.parse().unwrap())
            .unwrap_or(0);
        let mut body = vec![0; len];
        r.read_exact(&mut body).unwrap();
        let req = Seen {
            request_line: request_line.trim_end().into(),
            headers,
            body: String::from_utf8(body).unwrap(),
            connection: id,
        };
        seen.lock().unwrap().push(req.clone());
        match handler(&req) {
            Answer::Close => return,
            Answer::Garbage => {
                let _ = w.write_all(b"SSH-2.0-OpenSSH_9.6\r\n");
                return;
            }
            Answer::Http { status, body, delay } => {
                std::thread::sleep(delay);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: text/xml;charset=UTF-8\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                    body.len()
                );
                if w.write_all(head.as_bytes()).and_then(|_| w.write_all(body.as_bytes())).is_err() {
                    return;
                }
            }
        }
    }
}

/// uuid_zpravy of the request, so the answer belongs to it.
fn uuid_of(xml: &str) -> String {
    xml.split("uuid_zpravy=\"").nth(1).unwrap()[..36].to_string()
}

fn confirmed(req: &Seen) -> Answer {
    ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><eet:Odpoved xmlns:eet="http://fs.gov.cz/eet/schema/v4"><eet:Hlavicka uuid_zpravy="{}" dat_prij="2026-12-15T10:00:01+01:00"/><eet:Potvrzeni pok="{POK}" test="true"/></eet:Odpoved></soapenv:Body></soapenv:Envelope>"#,
        uuid_of(&req.body)
    ))
}

fn ok(body: String) -> Answer {
    Answer::Http { status: 200, body, delay: Duration::ZERO }
}

fn fault(code: &str) -> Answer {
    Answer::Http {
        status: 500,
        body: format!(
            r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><soapenv:Fault><faultcode>soapenv:{code}</faultcode><faultstring>mock {code} fault</faultstring></soapenv:Fault></soapenv:Body></soapenv:Envelope>"#
        ),
        delay: Duration::ZERO,
    }
}

fn status(code: u16) -> Answer {
    Answer::Http { status: code, body: format!("<html>{code}</html>"), delay: Duration::ZERO }
}

fn service(url: &str) -> EetService {
    let der = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/playground-CZ00000019.p12")).unwrap();
    let cert = CashierCert::from_p12_der(&der, "aaaa1111").unwrap();
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "L0001".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    let transport = HttpTransport::new(url, Duration::from_secs(2));
    EetService::new(identity, cert, Box::new(transport), Spool::in_memory()).unwrap()
}

fn sale(n: &str) -> RegisterSale {
    RegisterSale {
        porad_cis: n.into(),
        dat_trzby: NaiveDateTime::parse_from_str("2026-12-15 10:00:00", "%Y-%m-%d %H:%M:%S").unwrap(),
        celk_trzba: "137.00".parse().unwrap(),
        id_pokl: None,
        urceno_cerp_zuct: None,
        cerp_zuct: None,
    }
}

/// The request on the wire as EETServiceSOAP.wsdl (v4.1) describes it, and a
/// real confirmation read back from HTTP.
#[test]
fn request_on_the_wire_follows_the_wsdl() {
    let eet = MockEet::start(confirmed);
    let svc = service(&eet.url);
    let o = svc.record(&sale("1"));
    assert!(matches!(o, Outcome::Confirmed { ref pok, .. } if pok == POK), "{o:?}");

    let seen = eet.seen();
    assert_eq!(seen.len(), 1);
    let r = &seen[0];
    assert_eq!(r.request_line, format!("POST {PATH} HTTP/1.1"));
    // <soap:operation soapAction="http://fs.gov.cz/eet/OdeslaniTrzby"/>
    assert_eq!(r.header("SOAPAction"), Some("http://fs.gov.cz/eet/OdeslaniTrzby"));
    assert_eq!(r.header("Content-Type"), Some("text/xml; charset=utf-8"));
    assert!(r.header("User-Agent").unwrap().starts_with("openeet/"));
    assert_eq!(r.header("Content-Length").unwrap().parse::<usize>().unwrap(), r.body.len());
    // The signed SOAP message itself, unchanged on the way.
    assert!(r.body.starts_with("<?xml") || r.body.starts_with("<soapenv:Envelope"), "{}", &r.body[..60]);
    assert!(r.body.contains("<ds:SignatureValue>"));
    assert!(r.body.contains("porad_cis=\"1\""));
    assert!(r.body.contains("celk_trzba=\"137.00\""));
    assert!(r.body.is_ascii());
}

/// SOAP faults come with HTTP 500: the body is read, not thrown away.
/// Client fault = our request is wrong (blocks), Server fault = their problem (resend).
#[test]
fn soap_fault_with_http_500_is_read() {
    let eet = MockEet::start(|_| fault("Client"));
    let o = service(&eet.url).record(&sale("2"));
    assert!(matches!(o, Outcome::Rejected { ref text, .. } if text.contains("mock Client fault")), "{o:?}");

    let eet = MockEet::start(|_| fault("Server"));
    let svc = service(&eet.url);
    let o = svc.record(&sale("3"));
    assert!(matches!(o, Outcome::Queued { .. }), "{o:?}");
    assert_eq!(svc.with_spool(|s| s.count(State::Pending)), 1);
}

/// Any other HTTP status (proxy error page, maintenance, wrong URL) is "no
/// answer": the sale waits and is sent again once the server answers.
#[test]
fn other_http_status_means_send_again_later() {
    for code in [404, 502, 503] {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let eet = MockEet::start(move |req| if c.fetch_add(1, Ordering::SeqCst) == 0 { status(code) } else { confirmed(req) });
        let svc = service(&eet.url);
        let o = svc.record(&sale(&format!("S{code}")));
        assert!(matches!(o, Outcome::Queued { ref reason } if reason.contains(&code.to_string())), "{code}: {o:?}");
        assert_eq!(svc.retry_pending().unwrap(), (1, 0, 0), "{code}");
        let seen = eet.seen();
        assert!(seen[0].body.contains("prvni_zaslani=\"true\""));
        assert!(seen[1].body.contains("prvni_zaslani=\"false\""));
        assert_ne!(uuid_of(&seen[0].body), uuid_of(&seen[1].body), "resend needs a new uuid_zpravy");
    }
}

/// Broken connections: server hangs up, answers with something that is not
/// HTTP, or nothing listens at all. All are "send again later", never a crash
/// and never a blocked register.
#[test]
fn broken_connections_mean_send_again_later() {
    for (name, eet) in [("hang up", MockEet::start(|_| Answer::Close)), ("not http", MockEet::start(|_| Answer::Garbage))] {
        let t = HttpTransport::new(&eet.url, Duration::from_secs(2));
        assert!(matches!(t.post("<x/>"), PostResult::NoAnswer(_)), "{name}");
    }
    // A port nobody listens on.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let t = HttpTransport::new(&format!("http://127.0.0.1:{port}{PATH}"), Duration::from_secs(2));
    let start = Instant::now();
    assert!(matches!(t.post("<x/>"), PostResult::NoAnswer(_)));
    assert!(start.elapsed() < Duration::from_secs(2));
}

/// A name that does not resolve (DNS down) gives up within the limit, so the
/// register is not kept waiting.
#[test]
fn unknown_host_gives_up_quickly() {
    let t = HttpTransport::new(&format!("http://no-such-host.invalid{PATH}"), Duration::from_secs(2));
    let start = Instant::now();
    assert!(matches!(t.post("<x/>"), PostResult::NoAnswer(_)));
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
}

/// § 19 ZoET: a server slower than the response limit counts as no answer,
/// and openeet stops waiting at the limit (the register waits for us).
#[test]
fn slow_server_is_cut_off_at_the_limit() {
    let eet = MockEet::start(|_| Answer::Http { status: 200, body: "<late/>".into(), delay: Duration::from_secs(4) });
    let t = HttpTransport::new(&eet.url, Duration::from_secs(2));
    let start = Instant::now();
    assert!(matches!(t.post("<x/>"), PostResult::NoAnswer(_)));
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(1900) && took < Duration::from_millis(3500), "{took:?}");
}

/// The limit can never be set under the legal minimum of 2 s: an answer
/// after 1 s still counts even when 100 ms was asked for.
#[test]
fn limit_is_never_below_two_seconds() {
    let eet = MockEet::start(|_| Answer::Http { status: 200, body: "<ok/>".into(), delay: Duration::from_secs(1) });
    let t = HttpTransport::new(&eet.url, Duration::from_millis(100));
    assert_eq!(t.post("<x/>"), PostResult::Body("<ok/>".into()));
}

/// Regression for the missing FIKs of 2026-12-15: a reused keep-alive
/// connection had gone stale after ~5 min idle. Every send must open its
/// own connection, even when the server offers keep-alive.
#[test]
fn every_send_uses_a_fresh_connection() {
    let eet = MockEet::start(confirmed);
    let svc = service(&eet.url);
    for n in 1..=3 {
        assert!(matches!(svc.record(&sale(&format!("K{n}"))), Outcome::Confirmed { .. }));
    }
    let ids: Vec<usize> = eet.seen().iter().map(|s| s.connection).collect();
    assert_eq!(ids, vec![1, 2, 3]);
    assert_eq!(eet.connections.load(Ordering::SeqCst), 3);
}
