//! HTTPS transport to the EET central system.

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::message::SOAP_ACTION;

pub const PRODUCTION_URL: &str = "https://trzbyeet.gov.cz/eet/services/EETServiceSOAP/v4";
pub const PLAYGROUND_URL: &str = "https://pg.trzbyeet.gov.cz/eet/services/EETServiceSOAP/v4";

/// Legal minimum for the response time limit (§ 19 ZoET).
pub const MIN_TIMEOUT: Duration = Duration::from_secs(2);

/// What came back from one HTTP attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostResult {
    /// A response body (HTTP 200 or a SOAP fault with HTTP 500).
    Body(String),
    /// No usable answer: timeout, DNS, TLS, connection or unexpected HTTP status.
    /// The sale must be sent again later.
    NoAnswer(String),
}

/// Anything that can deliver a signed SOAP message. Mocked in tests.
pub trait Transport: Send + Sync {
    fn post(&self, xml: &str) -> PostResult;
}

pub struct HttpTransport {
    url: String,
    agent: ureq::Agent,
}

impl HttpTransport {
    /// `timeout` is the response time limit; values under 2 s are raised to 2 s.
    pub fn new(url: &str, timeout: Duration) -> Self {
        let timeout = timeout.max(MIN_TIMEOUT);
        let agent = ureq::AgentBuilder::new()
            .resolver(TimedResolver::default())
            .timeout(timeout)
            .user_agent(concat!("openeet/", env!("CARGO_PKG_VERSION")))
            // No keep-alive: a fresh connection for every send. On the real RPi
            // a pooled connection left idle for more than ~5 minutes had been
            // dropped by the server or the router, so the next sale got
            // "Connection reset by peer" and printed without FIK (about every
            // second sale on 2026-12-15). A new TLS handshake fits easily in
            // the 2 s limit (same second in the debug log).
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .build();
        HttpTransport { url: url.to_string(), agent }
    }
}

impl Transport for HttpTransport {
    fn post(&self, xml: &str) -> PostResult {
        log::trace!("EET request to {}:\n{xml}", self.url);
        let res = self
            .agent
            .post(&self.url)
            .set("Content-Type", "text/xml; charset=utf-8")
            .set("SOAPAction", SOAP_ACTION)
            .send_string(xml);
        match res {
            Ok(r) => read_body(r),
            // SOAP faults come back with HTTP 500 and a body worth parsing.
            Err(ureq::Error::Status(500, r)) => read_body(r),
            Err(ureq::Error::Status(code, _)) => PostResult::NoAnswer(format!("HTTP {code}")),
            Err(e) => PostResult::NoAnswer(e.to_string()),
        }
    }
}

/// Time allowed for a DNS lookup. ureq's timeout does not cover DNS, and a
/// lookup with the internet down can block for 5–30 s while the register waits.
const DNS_LIMIT: Duration = Duration::from_secs(1);

/// DNS lookup with a time limit; falls back to the last good answer.
#[derive(Default)]
struct TimedResolver {
    last_good: Arc<Mutex<HashMap<String, Vec<SocketAddr>>>>,
}

impl ureq::Resolver for TimedResolver {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        let (tx, rx) = mpsc::channel();
        let host = netloc.to_string();
        // A stuck lookup finishes (or times out in libc) on its own thread.
        std::thread::spawn(move || {
            let _ = tx.send(host.to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
        });
        let cached = || self.last_good.lock().unwrap().get(netloc).cloned();
        match rx.recv_timeout(DNS_LIMIT) {
            Ok(Ok(addrs)) if !addrs.is_empty() => {
                self.last_good.lock().unwrap().insert(netloc.to_string(), addrs.clone());
                Ok(addrs)
            }
            Ok(Err(e)) => cached().ok_or(e),
            _ => cached().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, format!("DNS lookup of {netloc} timed out"))
            }),
        }
    }
}

fn read_body(r: ureq::Response) -> PostResult {
    let status = r.status();
    if let Some(id) = r.header("X-Global-Transaction-Id") {
        log::debug!("X-Global-Transaction-Id: {id}");
    }
    match r.into_string() {
        Ok(s) => {
            log::trace!("EET reply (HTTP {}):\n{s}", status);
            PostResult::Body(s)
        }
        Err(e) => PostResult::NoAnswer(format!("reading response: {e}")),
    }
}
