//! Records sales: sign, send, interpret the answer, resend later.
//!
//! Nothing is written to disk for a sale that is confirmed on the first try.
//! Only unconfirmed sales go to the [`Spool`] (see there for why).

use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, FixedOffset, Utc};

use crate::cert::CashierCert;
use crate::client::{PostResult, Transport};
use crate::error::Result;
use crate::message::{Header, build_signed_request, new_header};
use crate::model::{Amount, RegisterIdentity, RegisterSale, SaleData, format_datetime};
use crate::response::{Reply, Warning, error_code_meaning, parse_reply};
use crate::spool::{Entry, Receipt, Spool, State, is_repeat, sale_key};

/// Hours within which an unconfirmed sale must be delivered (§ 20 ZoET).
pub const RESEND_LIMIT_HOURS: i64 = 48;

/// How many recently confirmed sales are remembered (in memory only) so that
/// a register repeating a sale gets the same POK without a second message.
const RECENT_CONFIRMED: usize = 1000;

/// Result of recording one sale, reported back to the cash register.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Recorded by the tax administration. `test` = Playground, POK not valid.
    Confirmed { pok: String, test: bool, warnings: Vec<Warning> },
    /// Not confirmed yet; kept in the spool and resent automatically.
    Queued { reason: String },
    /// Rejected by the server; needs attention (certificate, data, config).
    Rejected { code: i32, text: String },
    /// The register sent data that cannot be put into an EET message.
    Invalid { text: String },
}

impl Ledger {
    /// Selling goes on when the disk write fails: the sale stays in memory and
    /// the cashier gets a warning.
    fn save(&mut self, entry: Entry) {
        let number = entry.data.porad_cis.clone();
        if let Err(e) = self.spool.put(entry) {
            log::error!("sale {number}: cannot save it, kept in memory only: {e}");
        }
    }
}

/// Result of one send attempt.
enum Attempt {
    Confirmed { pok: String, test: bool, warnings: Vec<Warning> },
    Retry { code: Option<i32>, reason: String },
    Reject { code: i32, text: String },
}

pub struct EetService {
    identity: RegisterIdentity,
    cert: CashierCert,
    transport: Box<dyn Transport>,
    ledger: Mutex<Ledger>,
}

/// Result of a message in verification mode. It is never stored or resent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// The server found the message valid.
    Valid { warnings: Vec<Warning> },
    Rejected { code: i32, text: String },
    NoAnswer { reason: String },
    /// Found before sending anything.
    CertificateExpired,
    /// The test sale itself cannot be put into an EET message.
    Invalid { text: String },
}

/// Something the cashier should know; the sale goes on. The register driver
/// writes the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CashierWarning {
    /// Unsent sales are not safe on disk (partition missing, read-only, full, damaged).
    Storage,
    /// So many sale files cannot be read and need a person.
    CorruptSales(usize),
    /// Sales have been waiting too long.
    Offline { count: usize, oldest: chrono::Duration },
}

/// Everything openeet knows about sales. One lock covers it, so a sale is
/// always seen as either unsent, being sent or confirmed.
struct Ledger {
    spool: Spool,
    /// Keys of sales whose message is on the way right now.
    in_flight: HashSet<String>,
    recent: VecDeque<Confirmed>,
}

struct Confirmed {
    data: SaleData,
    pok: String,
    test: bool,
}

/// Who asked for a send, and so who gets the answer.
#[derive(Clone, Copy, PartialEq)]
enum Asker {
    Register,
    Background,
}

impl EetService {
    pub fn new(
        identity: RegisterIdentity,
        cert: CashierCert,
        transport: Box<dyn Transport>,
        spool: Spool,
    ) -> Result<Self> {
        if let Some(cn) = cert.eic()
            && cn != identity.eic_popl
        {
            log::warn!(
                "certificate is for {cn} but eic_popl is {}; the server will warn (code 1)",
                identity.eic_popl
            );
        }
        Ok(EetService {
            identity,
            cert,
            transport,
            ledger: Mutex::new(Ledger { spool, in_flight: HashSet::new(), recent: VecDeque::new() }),
        })
    }

    pub fn identity(&self) -> &RegisterIdentity {
        &self.identity
    }

    pub fn cert(&self) -> &CashierCert {
        &self.cert
    }

    pub fn with_spool<T>(&self, f: impl FnOnce(&mut Spool) -> T) -> T {
        f(&mut self.ledger().spool)
    }

    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().expect("ledger lock poisoned")
    }

    /// Records a sale coming from the register.
    pub fn record(&self, sale: &RegisterSale) -> Outcome {
        let mut data = match SaleData::new(&self.identity, sale) {
            Ok(d) => d,
            Err(e) => return Outcome::Invalid { text: e.to_string() },
        };
        let entry = {
            let mut l = self.ledger();
            if let Some(c) = l.recent.iter().rev().find(|c| is_repeat(&c.data, Receipt::Issued, &data)) {
                return Outcome::Confirmed { pok: c.pok.clone(), test: c.test, warnings: vec![] };
            }
            // A repeated sale keeps its first time: EET takes another time for
            // another sale. The rest comes from the current settings, which may
            // have been corrected since EET rejected it.
            let known = l.spool.find_repeated(&data).cloned();
            if let Some(k) = &known {
                data.dat_trzby = k.data.dat_trzby;
            }
            let key = sale_key(&data);
            if let Some(mut k) = known.clone()
                && l.in_flight.contains(&key)
            {
                // The register finishes the receipt now, whatever that send brings.
                k.receipt = Receipt::Issued;
                l.save(k);
                return Outcome::Queued { reason: "already being sent".into() };
            }
            // Saved before the send, so a power cut during sending cannot lose it;
            // deleted again once the POK arrives. This attempt is already counted,
            // because EET may get the message even if we never see the answer: a
            // leftover is then resent with prvni_zaslani=false.
            let entry = Entry {
                data,
                state: State::Pending,
                attempts: known.map_or(0, |k| k.attempts) + 1,
                receipt: Receipt::Open,
                last_error_code: None,
                last_error: Some("sending".into()),
            };
            l.in_flight.insert(key);
            l.save(entry.clone());
            entry
        };
        self.send(entry, Asker::Register)
    }

    /// Resends one sale from the spool; None if it is no longer there
    /// (confirmed in the meantime).
    fn resend(&self, key: &str) -> Option<Outcome> {
        let mut entry = {
            let mut l = self.ledger();
            if l.in_flight.contains(key) {
                return Some(Outcome::Queued { reason: "already being sent".into() });
            }
            let e = l.spool.get(key)?.clone();
            l.in_flight.insert(key.to_string());
            e
        };
        if let Some(h) = overdue_hours(&entry.data.dat_trzby) {
            log::error!(
                "sale {} is {h} h old and still unconfirmed; the legal limit is {RESEND_LIMIT_HOURS} h",
                entry.data.porad_cis
            );
        }
        entry.attempts += 1;
        Some(self.send(entry, Asker::Background))
    }

    /// Sends a sale marked as in flight (`entry.attempts` includes this send)
    /// and stores the result.
    fn send(&self, mut entry: Entry, asker: Asker) -> Outcome {
        let attempt = self.attempt(&entry.data, entry.attempts == 1, entry.attempts);
        let key = sale_key(&entry.data);
        let mut l = self.ledger();
        l.in_flight.remove(&key);
        // May have changed during the send (the register repeated the sale).
        if let Some(now) = l.spool.get(&key) {
            entry.receipt = now.receipt;
        }
        let number = entry.data.porad_cis.clone();
        match attempt {
            Attempt::Confirmed { pok, test, warnings } => {
                if let Err(e) = l.spool.remove(&key) {
                    log::error!("cannot delete confirmed sale {number}: {e}");
                }
                l.recent.push_back(Confirmed { data: entry.data, pok: pok.clone(), test });
                if l.recent.len() > RECENT_CONFIRMED {
                    l.recent.pop_front();
                }
                log::info!("sale {number}: confirmed, POK {pok}");
                Outcome::Confirmed { pok, test, warnings }
            }
            Attempt::Retry { code, reason } => {
                log::warn!("sale {number}: not confirmed ({reason}), will resend");
                entry.state = State::Pending;
                if asker == Asker::Register {
                    entry.receipt = Receipt::Issued;
                }
                entry.last_error_code = code;
                entry.last_error = Some(reason.clone());
                l.save(entry);
                Outcome::Queued { reason }
            }
            Attempt::Reject { code, text } => {
                log::error!("sale {number}: rejected with error {code}: {text}");
                entry.state = State::Rejected;
                entry.last_error_code = Some(code);
                entry.last_error = Some(text.clone());
                l.save(entry);
                Outcome::Rejected { code, text }
            }
        }
    }

    /// One signed send. Never touches the spool.
    fn attempt(&self, data: &SaleData, first: bool, number: u32) -> Attempt {
        let header = new_header(first, false);
        let mode = if first { "first send" } else { "resend" };
        log::info!("{}", describe_send(mode, number, &header, data));
        let req = match build_signed_request(&self.cert, &header, data) {
            Ok(r) => r,
            Err(e) => return Attempt::Retry { code: None, reason: format!("signing failed: {e}") },
        };
        let body = match self.transport.post(&req.xml) {
            PostResult::NoAnswer(why) => return Attempt::Retry { code: None, reason: why },
            PostResult::Body(b) => b,
        };
        match parse_reply(&body) {
            Err(e) => Attempt::Retry { code: None, reason: e.to_string() },
            Ok(Reply::Confirmed { pok, test, warnings, uuid_zpravy, .. }) => {
                if let Some(u) = &uuid_zpravy
                    && !u.eq_ignore_ascii_case(&req.uuid_zpravy)
                {
                    return Attempt::Retry {
                        code: None,
                        reason: format!("answer is for message {u}, sent {}", req.uuid_zpravy),
                    };
                }
                for w in &warnings {
                    log::warn!("sale {}: warning {}: {}", data.porad_cis, w.code, w.text);
                }
                Attempt::Confirmed { pok, test, warnings }
            }
            Ok(Reply::Error { code, text, .. }) => {
                let text = if text.is_empty() { error_code_meaning(code).to_string() } else { text };
                if is_retryable(code) {
                    Attempt::Retry { code: Some(code), reason: format!("{code}: {text}") }
                } else {
                    Attempt::Reject { code, text }
                }
            }
            Ok(Reply::Fault { text, server: true }) => {
                Attempt::Retry { code: None, reason: format!("SOAP fault (server): {text}") }
            }
            Ok(Reply::Fault { text, server: false }) => Attempt::Reject { code: SOAP_FAULT, text },
        }
    }

    /// Sends a sale in verification mode (`overeni=true`). Nothing is stored
    /// here or at the tax administration; use it to check setup and certificate.
    pub fn verify(&self, sale: &RegisterSale) -> Result<Check> {
        let data = match SaleData::new(&self.identity, sale) {
            Ok(d) => d,
            Err(e) => return Ok(Check::Invalid { text: e.to_string() }),
        };
        let header = new_header(true, true);
        log::info!("{}", describe_send("check", 1, &header, &data));
        let req = build_signed_request(&self.cert, &header, &data)?;
        Ok(match self.transport.post(&req.xml) {
            PostResult::NoAnswer(reason) => Check::NoAnswer { reason },
            PostResult::Body(b) => match parse_reply(&b)? {
                Reply::Error { code: 0, warnings, .. } => Check::Valid { warnings },
                Reply::Error { code, text, .. } => Check::Rejected { code, text },
                Reply::Fault { text, server: true } => Check::NoAnswer { reason: text },
                Reply::Fault { text, server: false } => Check::Rejected { code: SOAP_FAULT, text },
                Reply::Confirmed { pok, warnings, .. } => {
                    log::warn!("EET recorded a message sent in verification mode, POK {pok}");
                    Check::Valid { warnings }
                }
            },
        })
    }

    /// Tests the whole way to EET, as the register's echo test wants it: the
    /// certificate and one message in verification mode.
    pub fn check_setup(&self) -> Result<Check> {
        if let Ok(d) = self.cert.days_left()
            && d < 0
        {
            return Ok(Check::CertificateExpired);
        }
        self.verify(&RegisterSale {
            porad_cis: format!("ECHO{}", Utc::now().timestamp()),
            dat_trzby: Utc::now().with_timezone(&chrono_tz::Europe::Prague).naive_local(),
            celk_trzba: Amount::from_halere(100).expect("1.00 is a valid amount"),
            id_pokl: None,
            urceno_cerp_zuct: None,
            cerp_zuct: None,
        })
    }

    /// Unconfirmed (pending) sales: how many, and how old the oldest one is.
    pub fn unsent_summary(&self) -> Option<(usize, chrono::Duration)> {
        self.with_spool(|s| {
            let times: Vec<_> = s
                .entries()
                .filter(|(_, e)| e.state == State::Pending)
                .map(|(_, e)| e.data.dat_trzby)
                .collect();
            let oldest = times.iter().min()?;
            Some((times.len(), Utc::now() - oldest.with_timezone(&Utc)))
        })
    }

    /// Warning for the cashier at each payment: storage trouble always, unsent
    /// sales once the oldest has waited longer than `offline_limit` (None = never).
    pub fn register_warning(&self, offline_limit: Option<chrono::Duration>) -> Option<CashierWarning> {
        let (storage, corrupt) = self.with_spool(|s| (s.storage_problem(), s.corrupt()));
        if storage.is_some() {
            return Some(CashierWarning::Storage);
        }
        if corrupt > 0 {
            return Some(CashierWarning::CorruptSales(corrupt));
        }
        let limit = offline_limit?;
        let (count, oldest) = self.unsent_summary()?;
        (oldest >= limit).then_some(CashierWarning::Offline { count, oldest })
    }

    /// Resends every pending sale once. Returns (confirmed, still pending, rejected).
    pub fn retry_pending(&self) -> Result<(usize, usize, usize)> {
        let keys = self.with_spool(|s| {
            s.sync();
            s.pending_keys()
        });
        let (mut ok, mut wait, mut bad) = (0, 0, 0);
        let total = keys.len();
        // One sale that keeps failing must not hold back all the others, so a
        // failure only ends the round after a few in a row (= server or
        // network down; don't hammer it).
        let mut failed_in_row = 0;
        for (i, key) in keys.iter().enumerate() {
            let Some(outcome) = self.resend(key) else { continue };
            match outcome {
                Outcome::Confirmed { .. } => {
                    ok += 1;
                    failed_in_row = 0;
                }
                Outcome::Rejected { .. } | Outcome::Invalid { .. } => bad += 1,
                _ => {
                    wait += 1;
                    failed_in_row += 1;
                    if failed_in_row >= RETRY_STOP_AFTER {
                        wait += total - i - 1;
                        break;
                    }
                }
            }
        }
        Ok((ok, wait, bad))
    }
}

/// One readable line with what goes to EET: the send mode and the filled
/// data fields (not the signed XML; `RUST_LOG=openeet=trace` shows that).
/// Optional fields appear only when set.
pub fn describe_send(mode: &str, attempt: u32, h: &Header, d: &SaleData) -> String {
    let mut s = format!(
        "EET send [{mode}, attempt {attempt}] prvni_zaslani={} overeni={} uuid_zpravy={} dat_odesl={} | \
         eic_popl={} id_jednotky={} id_pokl={} porad_cis={} dat_trzby={} celk_trzba={}",
        h.prvni_zaslani,
        h.overeni,
        h.uuid_zpravy,
        h.dat_odesl,
        d.eic_popl,
        d.id_jednotky,
        d.id_pokl,
        d.porad_cis,
        format_datetime(&d.dat_trzby),
        d.celk_trzba,
    );
    if let Some(e) = &d.eic_poverujiciho {
        s += &format!(" eic_poverujiciho={e}");
    }
    if d.povereni_vice_popl {
        s += " povereni_vice_popl=true";
    }
    if let Some(a) = d.urceno_cerp_zuct {
        s += &format!(" urceno_cerp_zuct={a}");
    }
    if let Some(a) = d.cerp_zuct {
        s += &format!(" cerp_zuct={a}");
    }
    s
}

/// Failed resends in a row that end a resend round.
const RETRY_STOP_AFTER: usize = 3;

/// Code used for a SOAP Client fault (not an EET code).
pub const SOAP_FAULT: i32 = -1000;

/// -1 is a temporary problem; 8 may be technical. Both are worth resending.
pub fn is_retryable(code: i32) -> bool {
    matches!(code, -1 | 8)
}

/// Hours since the sale if it is older than the legal resend limit.
fn overdue_hours(dat_trzby: &DateTime<FixedOffset>) -> Option<i64> {
    let h = (Utc::now() - dat_trzby.with_timezone(&Utc)).num_hours();
    (h >= RESEND_LIMIT_HOURS).then_some(h)
}

#[cfg(test)]
mod describe_tests {
    use super::*;

    #[test]
    fn send_line_shows_mode_and_filled_fields_only() {
        let h = Header {
            uuid_zpravy: "u-1".into(),
            dat_odesl: "2026-12-15T18:00:05+01:00".into(),
            prvni_zaslani: false,
            overeni: false,
        };
        let mut d = SaleData {
            eic_popl: "CZ00000019".into(),
            eic_poverujiciho: None,
            povereni_vice_popl: false,
            id_jednotky: 11,
            id_pokl: "L0001".into(),
            porad_cis: "137062".into(),
            dat_trzby: "2026-12-15T18:00:00+01:00".parse().unwrap(),
            celk_trzba: Amount::from_halere(13700).unwrap(),
            urceno_cerp_zuct: None,
            cerp_zuct: None,
        };
        let line = describe_send("resend", 3, &h, &d);
        assert_eq!(
            line,
            "EET send [resend, attempt 3] prvni_zaslani=false overeni=false uuid_zpravy=u-1 \
             dat_odesl=2026-12-15T18:00:05+01:00 | eic_popl=CZ00000019 id_jednotky=11 \
             id_pokl=L0001 porad_cis=137062 dat_trzby=2026-12-15T18:00:00+01:00 celk_trzba=137.00"
        );
        d.cerp_zuct = Some(Amount::from_halere(-500).unwrap());
        d.eic_poverujiciho = Some("CZ12345678".into());
        let line = describe_send("first send", 1, &h, &d);
        assert!(line.ends_with("celk_trzba=137.00 eic_poverujiciho=CZ12345678 cerp_zuct=-5.00"));
    }
}
