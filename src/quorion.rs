//! Quorion QMP 2000 (Czech EET firmware H4191024CZ) as the register link.
//!
//! The register talks to "the EET box" over USB (param 203 = 19, appears on the
//! Raspberry Pi as `/dev/ttyACM0`) or RS232 (param 203 = 1..8). openeet takes
//! the box's place. Protocol (see docs/quorion-protocol/eet-box-api.md):
//!
//! - Frame: `10 02` + payload (each `10` doubled) + `10 03` + CRC-16/MODBUS, high byte first.
//! - Payload = one text line `NNN=value`. Every frame is acknowledged with a
//!   one-byte frame `06` (ACK) or `15` (NAK, sender repeats).
//! - The register sends its request line by line and ends it with `999=... <kind>`
//!   (kind `receipt`, `offline`, `echo`, `test`). The box then answers line by
//!   line the same way and ends with `999=`.
//! - Status poll (P-mode 6009): the single line `000=V1.10`, ACK only.
//!
//! What the register gets back (reply tags the register reads):
//! - `001` status (`0` = OK), `002` FIK = 39 chars hex with dashes. The EET 2.0
//!   POK has exactly this shape (UUID + `-` + 2 hex), so it goes into `002` and
//!   the register prints it where it used to print the FIK.
//! - `006` BKP (44 chars), `010..018` error text lines, `000` box release,
//!   `005` / `007` shown on the echo slip.
//!
//! Points marked HW-TEST are guesses that the first test on the real register settles.

use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;

use crate::error::{Error, Result};
use crate::model::{Amount, RegisterSale};
use crate::register::RegisterLink;
use crate::service::Outcome;

const DLE: u8 = 0x10;
const STX: u8 = 0x02;
const ETX: u8 = 0x03;
const ACK: u8 = 0x06;
const NAK: u8 = 0x15;

/// Waiting for the register's ACK after each reply line (the register waits 5 s per line).
const ACK_TIMEOUT: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(3) };
const SEND_TRIES: usize = 3;
/// A request whose lines stop arriving for this long is dropped.
const LINE_GAP: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(10) };

/// HW-TEST: BKP filler. EET 2.0 has no BKP; the register may need tag 006 to
/// print the receipt. 40 hex digits in the BKP layout.
const BKP_FILLER: &str = "00000000-00000000-00000000-00000000-00000000";

/// Status codes the register knows from the old box (manual: 991..999).
pub const STATUS_SERVER_ERROR: i32 = 997;
pub const STATUS_NO_SETTINGS: i32 = 996;
pub const STATUS_CERT_EXPIRED: i32 = 995;

pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

pub fn build_frame(payload: &[u8]) -> Vec<u8> {
    let crc = crc16_modbus(payload);
    let mut f = Vec::with_capacity(payload.len() + 6);
    f.extend_from_slice(&[DLE, STX]);
    for &b in payload {
        f.push(b);
        if b == DLE {
            f.push(DLE);
        }
    }
    f.extend_from_slice(&[DLE, ETX, (crc >> 8) as u8, crc as u8]);
    f
}

/// Longest frame payload kept; anything longer is garbage.
const MAX_FRAME: usize = 1024;

/// Byte-by-byte frame decoder (DLE STX / DLE ETX framing).
#[derive(Default)]
struct Decoder {
    state: u8,
    buf: Vec<u8>,
    crc_hi: u8,
}

impl Decoder {
    /// Feeds one byte; returns a complete frame with a good CRC.
    fn push(&mut self, x: u8) -> Option<Vec<u8>> {
        match self.state {
            1 => {
                self.state = 0;
                match x {
                    STX => self.buf.clear(),
                    ETX => self.state = 2,
                    _ => self.buf.push(x),
                }
            }
            2 => {
                self.crc_hi = x;
                self.state = 3;
            }
            3 => {
                self.state = 0;
                let data = std::mem::take(&mut self.buf);
                if (((self.crc_hi as u16) << 8) | x as u16) == crc16_modbus(&data) {
                    return Some(data);
                }
                log::warn!("quorion: bad CRC, frame dropped: {:02x?}", data);
            }
            _ if x == DLE => self.state = 1,
            _ => {
                // Line noise or a wrong baud rate must not grow memory
                // forever (the register itself caps a frame at 255 bytes).
                if self.buf.len() >= MAX_FRAME {
                    self.buf.clear();
                }
                self.buf.push(x)
            }
        }
        None
    }
}

const CP1250: &[(char, u8)] = &[
    ('á', 0xE1), ('č', 0xE8), ('ď', 0xEF), ('é', 0xE9), ('ě', 0xEC), ('í', 0xED), ('ň', 0xF2),
    ('ó', 0xF3), ('ř', 0xF8), ('š', 0x9A), ('ť', 0x9D), ('ú', 0xFA), ('ů', 0xF9), ('ý', 0xFD),
    ('ž', 0x9E), ('Á', 0xC1), ('Č', 0xC8), ('Ď', 0xCF), ('É', 0xC9), ('Ě', 0xCC), ('Í', 0xCD),
    ('Ň', 0xD2), ('Ó', 0xD3), ('Ř', 0xD8), ('Š', 0x8A), ('Ť', 0x8D), ('Ú', 0xDA), ('Ů', 0xD9),
    ('Ý', 0xDD), ('Ž', 0x8E),
];

/// Text to the register's code page (cp1250, Czech letters; others become '?').
pub fn encode_cp1250(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c as u8
            } else {
                CP1250.iter().find(|(k, _)| *k == c).map(|(_, v)| *v).unwrap_or(b'?')
            }
        })
        .collect()
}

pub fn decode_cp1250(b: &[u8]) -> String {
    b.iter()
        .map(|&x| {
            if x.is_ascii() {
                x as char
            } else {
                CP1250.iter().find(|(_, v)| *v == x).map(|(k, _)| *k).unwrap_or('?')
            }
        })
        .collect()
}

/// What the register asked for, from the kind word in its `999=` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Sale(RegisterSale),
    Echo,
}

/// Turns the request lines into a sale (or echo).
///
/// Used tags: 120 sale time, 150 total, 155 receipt number, 153 = repeated send.
/// VAT lines 121..129 are not needed by EET 2.0 and only logged.
pub fn parse_request(lines: &[String]) -> Result<Request> {
    let end = lines.last().map(String::as_str).unwrap_or("");
    let kind = end.trim_start_matches("999=").to_ascii_lowercase();
    if kind.contains("echo") || kind.contains("test") {
        return Ok(Request::Echo);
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
    Ok(Request::Sale(RegisterSale {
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

/// Warning code in tag 101. The register shows the 110..118 text on the display,
/// completes the sale and marks the receipt (tested on the real register 2026-12-10).
/// 101 code for openeet's own "offline too long" warning (EET's own warnings
/// use their kod_varov 1..7).
pub const WARNING_OFFLINE: i32 = 90;

/// Reply lines for a sale outcome. `warning` is shown to the cashier without
/// blocking the sale (only when the sale itself succeeds, status 0).
pub fn reply_for(outcome: &Outcome, info: &BoxInfo, warning: Option<&str>) -> Vec<String> {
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
        Outcome::Verified { .. } => r.push("001=0".into()),
    }
    // Non-blocking warnings (tag 101 + text in 110..118): EET's own warnings on
    // a confirmed sale, then openeet's offline warning.
    let mut code = None;
    let mut texts = Vec::new();
    if let Outcome::Confirmed { warnings, .. } = outcome {
        for w in warnings {
            code.get_or_insert(w.code);
            let t = if w.text.trim().is_empty() {
                crate::response::warning_code_meaning(w.code)
            } else {
                w.text.trim()
            };
            texts.push(format!("EET varovani {}: {t}", w.code));
        }
    }
    if let Some(w) = warning
        && matches!(outcome, Outcome::Confirmed { .. } | Outcome::Queued { .. })
    {
        code.get_or_insert(WARNING_OFFLINE);
        texts.push(w.to_string());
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
pub fn echo_for(res: Result<Outcome>) -> EchoReply {
    let warned = |warnings: &[crate::response::Warning]| match warnings.first() {
        None => EchoReply { status: 0, text: vec![] },
        Some(w) => EchoReply {
            status: w.code,
            text: warnings
                .iter()
                .map(|w| {
                    let t = if w.text.trim().is_empty() {
                        crate::response::warning_code_meaning(w.code)
                    } else {
                        w.text.trim()
                    };
                    format!("EET varovani {}: {t}", w.code)
                })
                .collect(),
        },
    };
    match res {
        Ok(Outcome::Verified { warnings }) | Ok(Outcome::Confirmed { warnings, .. }) => warned(&warnings),
        Ok(Outcome::Queued { reason }) => {
            // Drop the URL, keep the cause (DNS, timeout, ...).
            let cause = reason.rsplit_once("/v4: ").map(|(_, c)| c).unwrap_or(&reason);
            EchoReply { status: 999, text: vec![format!("EET server nedostupny: {cause}")] }
        }
        Ok(Outcome::Rejected { code, text }) => {
            EchoReply { status: STATUS_SERVER_ERROR, text: vec![format!("EET chyba {code}: {text}")] }
        }
        Ok(Outcome::Invalid { text }) => EchoReply { status: STATUS_NO_SETTINGS, text: vec![text] },
        Err(e) => EchoReply { status: STATUS_SERVER_ERROR, text: vec![e.to_string()] },
    }
}

/// Echo test from the register (P-mode 6000 + TYPE): checks the certificate and
/// sends one message in verification mode, so "Echo OK" means the whole chain works.
pub fn echo_check(svc: &crate::service::EetService) -> EchoReply {
    if let Ok(d) = svc.cert().days_left()
        && d < 0
    {
        return EchoReply { status: STATUS_CERT_EXPIRED, text: vec!["Certifikat vyprsel".into()] };
    }
    let sale = RegisterSale {
        porad_cis: format!("ECHO{}", chrono::Utc::now().timestamp()),
        dat_trzby: chrono::Utc::now().with_timezone(&chrono_tz::Europe::Prague).naive_local(),
        celk_trzba: Amount::from_halere(100).expect("1.00 is a valid amount"),
        id_pokl: None,
        urceno_cerp_zuct: None,
        cerp_zuct: None,
    };
    echo_for(svc.verify(&sale))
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

/// The register link over a serial device (USB CDC or RS232).
///
/// `P` must return `ErrorKind::TimedOut` / `WouldBlock` (or 0 bytes) when no
/// byte arrives within its read timeout; serial ports opened by
/// [`open_serial`] do.
pub struct QuorionLink<P: Read + Write> {
    /// None after [`QuorionLink::close_port`]: the device file is released, so
    /// a replugged USB register gets the same /dev/ttyACM number again.
    port: Option<P>,
    dec: Decoder,
    info: BoxInfo,
    echo: Box<dyn FnMut() -> EchoReply + Send>,
    warning: Option<Box<dyn FnMut() -> Option<String> + Send>>,
    /// Sale time source: the RPi clock (the register clock
    /// drifts). `None` = keep the register's time (tests).
    /// Returns None while the RPi clock is not synchronised yet.
    clock: Option<fn() -> Option<NaiveDateTime>>,
    /// First RPi time per (receipt number, amount), so a register retry of the
    /// same receipt (after CLEAR) is the same sale for EET and for the spool.
    seen: std::collections::VecDeque<(String, i64, NaiveDateTime)>,
}

/// Current Czech local time on the RPi, once its clock is synchronised.
///
/// The RPi has no battery clock: after a boot without internet its time is
/// wrong until NTP syncs (systemd-timesyncd then creates the marker file).
/// Until then the register's own time is used.
pub fn prague_now() -> Option<NaiveDateTime> {
    if !std::path::Path::new("/run/systemd/timesync/synchronized").exists() {
        return None;
    }
    Some(chrono::Utc::now().with_timezone(&chrono_tz::Europe::Prague).naive_local())
}

impl<P: Read + Write> QuorionLink<P> {
    pub fn new(port: P, info: BoxInfo, echo: Box<dyn FnMut() -> EchoReply + Send>) -> Self {
        QuorionLink {
            port: Some(port),
            dec: Decoder::default(),
            info,
            echo,
            warning: None,
            clock: Some(prague_now),
            seen: Default::default(),
        }
    }

    /// Puts a freshly reopened port in place (after USB unplug or a link
    /// error). Keeps the remembered sale times, so a register retry of a
    /// receipt after the reconnect is still the same sale.
    pub fn set_port(&mut self, port: P) {
        self.port = Some(port);
        self.dec = Decoder::default();
    }

    /// Releases the port after a link error (USB unplug). Holding the old
    /// descriptor while the register re-enumerates makes the kernel give it
    /// the next number (/dev/ttyACM1), so it must be closed before reopening.
    pub fn close_port(&mut self) {
        self.port = None;
        self.dec = Decoder::default();
    }

    fn port(&mut self) -> std::io::Result<&mut P> {
        self.port
            .as_mut()
            .ok_or_else(|| std::io::Error::new(ErrorKind::NotConnected, "register port closed"))
    }

    /// Use the register's own sale time (tag 120) instead of the RPi clock.
    pub fn with_register_time(mut self) -> Self {
        self.clock = None;
        self
    }

    /// Asked after every sale: a text here is shown to the cashier as a
    /// non-blocking warning (e.g. "offline for more than an hour").
    pub fn with_warning(mut self, f: Box<dyn FnMut() -> Option<String> + Send>) -> Self {
        self.warning = Some(f);
        self
    }

    /// Next frame, or None after `timeout` (None timeout = wait forever).
    fn read_frame(&mut self, timeout: Option<Duration>) -> Result<Option<Vec<u8>>> {
        let end = timeout.map(|t| Instant::now() + t);
        let mut b = [0u8; 1];
        loop {
            if end.is_some_and(|e| Instant::now() >= e) {
                return Ok(None);
            }
            match self.port()?.read(&mut b) {
                Ok(0) => {
                    if end.is_none() {
                        // EOF on a non-serial stream (tests): link closed.
                        return Err(Error::Io(std::io::Error::new(ErrorKind::UnexpectedEof, "link closed")));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(_) => {
                    if let Some(f) = self.dec.push(b[0]) {
                        return Ok(Some(f));
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn send_frame(&mut self, payload: &[u8]) -> Result<()> {
        let port = self.port()?;
        port.write_all(&build_frame(payload))?;
        port.flush()?;
        Ok(())
    }

    /// Sends reply lines, each waiting for the register's ACK.
    fn send_lines(&mut self, lines: &[String]) -> Result<()> {
        for line in lines {
            log::debug!("quorion: box -> {line:?}");
            let payload = encode_cp1250(line);
            let mut acked = false;
            for _ in 0..SEND_TRIES {
                self.send_frame(&payload)?;
                match self.read_frame(Some(ACK_TIMEOUT))? {
                    Some(f) if f == [ACK] => {
                        acked = true;
                        break;
                    }
                    Some(f) if f == [NAK] => log::warn!("quorion: register NAKed {line:?}, resending"),
                    Some(f) => log::warn!("quorion: expected ACK, got {:02x?}", f),
                    None => log::warn!("quorion: no ACK for {line:?}"),
                }
            }
            if !acked {
                log::error!("quorion: register does not answer, reply abandoned");
                return Ok(());
            }
        }
        Ok(())
    }

    /// Collects one request (lines up to `999`). Answers status polls by itself.
    fn read_request(&mut self) -> Result<Vec<String>> {
        let mut lines: Vec<String> = Vec::new();
        loop {
            let timeout = if lines.is_empty() { None } else { Some(LINE_GAP) };
            let Some(f) = self.read_frame(timeout)? else {
                log::warn!("quorion: request stopped after {} line(s), dropped", lines.len());
                lines.clear();
                continue;
            };
            if f.len() <= 1 {
                continue; // stray ACK/NAK
            }
            self.send_frame(&[ACK])?;
            let text = decode_cp1250(&f);
            log::debug!("quorion: register -> {text:?}");
            if lines.last() == Some(&text) {
                continue; // our ACK got lost and the register repeated the line
            }
            if lines.is_empty() && text == "000=V1.10" {
                log::info!("quorion: status poll answered");
                continue;
            }
            let end = text.starts_with("999");
            lines.push(text);
            if end {
                return Ok(lines);
            }
        }
    }
}

impl<P: Read + Write> RegisterLink for QuorionLink<P> {
    fn next_sale(&mut self) -> Result<Option<RegisterSale>> {
        loop {
            let lines = self.read_request()?;
            log::info!("quorion: request {}", lines.join(" | "));
            match parse_request(&lines) {
                Ok(Request::Sale(mut s)) => {
                    let amount = s.celk_trzba.halere();
                    let prev = self.seen.iter().find(|(n, a, _)| *n == s.porad_cis && *a == amount);
                    let t = match prev {
                        Some((_, _, t)) => *t,
                        None => {
                            let t = match self.clock {
                                None => s.dat_trzby,
                                Some(c) => c().unwrap_or_else(|| {
                                    log::warn!("quorion: RPi clock not synchronised, using the register's time");
                                    s.dat_trzby
                                }),
                            };
                            // Remember the time even when it is the register's,
                            // so a retry of this receipt is always the same sale.
                            self.seen.push_back((s.porad_cis.clone(), amount, t));
                            if self.seen.len() > 100 {
                                self.seen.pop_front();
                            }
                            t
                        }
                    };
                    if t != s.dat_trzby {
                        log::info!("quorion: sale time {} (register said {})", t, s.dat_trzby);
                        s.dat_trzby = t;
                    }
                    return Ok(Some(s));
                }
                Ok(Request::Echo) => {
                    let e = (self.echo)();
                    let reply = echo_lines(&e, &self.info);
                    self.send_lines(&reply)?;
                }
                Err(e) => {
                    log::error!("quorion: cannot use request: {e}");
                    let reply = reply_for(&Outcome::Invalid { text: e.to_string() }, &self.info, None);
                    self.send_lines(&reply)?;
                }
            }
        }
    }

    fn report(&mut self, _sale: &RegisterSale, outcome: &Outcome) -> Result<()> {
        let warning = self.warning.as_mut().and_then(|f| f());
        let reply = reply_for(outcome, &self.info, warning.as_deref());
        self.send_lines(&reply)
    }
}

/// Devices to try for the configured `register_device`.
///
/// The configured path comes first. When it is a USB CDC device
/// (/dev/ttyACMn), every other /dev/ttyACM* follows: after a USB replug the
/// register can come back under another number (e.g. when something else
/// still held the old one). Other paths (by-id links, RS232) are used as given.
pub fn device_candidates(configured: &str) -> Vec<String> {
    let mut out = vec![configured.to_string()];
    if configured.starts_with("/dev/ttyACM") {
        let mut others: Vec<String> = std::fs::read_dir("/dev")
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| n.starts_with("ttyACM"))
                    .map(|n| format!("/dev/{n}"))
                    .filter(|p| p != configured)
                    .collect()
            })
            .unwrap_or_default();
        others.sort_by_key(|p| (p.len(), p.clone()));
        out.extend(others);
    }
    out
}

/// Opens the register: the configured device, or (for /dev/ttyACMn) another
/// /dev/ttyACM* if the configured one is gone. Returns the port and the path used.
pub fn open_register(configured: &str, baud: u32) -> Result<(Box<dyn serialport::SerialPort>, String)> {
    let mut first_err = None;
    for dev in device_candidates(configured) {
        match open_serial(&dev, baud) {
            Ok(p) => return Ok((p, dev)),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    Err(first_err.unwrap_or_else(|| Error::Config(format!("cannot open {configured}"))))
}

/// Opens the serial device (8N1, no flow control) with a short read timeout.
pub fn open_serial(device: &str, baud: u32) -> Result<Box<dyn serialport::SerialPort>> {
    serialport::new(device, baud)
        .timeout(Duration::from_millis(100))
        .open()
        .map_err(|e| Error::Config(format!("cannot open {device}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[test]
    fn crc_known_value() {
        // CRC-16/MODBUS check value for "123456789".
        assert_eq!(crc16_modbus(b"123456789"), 0x4B37);
    }

    #[test]
    fn frame_roundtrip_with_dle() {
        let p = b"155=1\x10x";
        let f = build_frame(p);
        let mut d = Decoder::default();
        let out: Vec<_> = f.iter().filter_map(|&b| d.push(b)).collect();
        assert_eq!(out, vec![p.to_vec()]);
    }

    #[test]
    fn bad_crc_dropped() {
        let mut f = build_frame(b"001=0");
        let n = f.len();
        f[n - 1] ^= 1;
        let mut d = Decoder::default();
        assert!(f.iter().all(|&b| d.push(b).is_none()));
    }

    #[test]
    fn line_noise_does_not_grow_memory() {
        let mut d = Decoder::default();
        for i in 0..100_000u32 {
            assert!(d.push((i % 200) as u8 + 0x20).is_none());
        }
        assert!(d.buf.len() <= MAX_FRAME);
        // A good frame after the noise still comes through.
        let p = b"999=";
        let out: Vec<_> = build_frame(p).iter().filter_map(|&b| d.push(b)).collect();
        assert_eq!(out, vec![p.to_vec()]);
    }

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
        let Request::Sale(s) = r else { panic!() };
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
        let Request::Sale(s) = r else { panic!() };
        assert_eq!(s.porad_cis, "136942");
        assert_eq!(s.celk_trzba.halere(), 27000);
        assert_eq!(s.dat_trzby.to_string(), "2026-12-10 17:28:35");
        assert_eq!(parse_request(&lines(&["000=V1.00", "100=V1.10", "159=01234567", "999=echo"])).unwrap(), Request::Echo);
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
        let Request::Sale(s) = r else { panic!() };
        assert_eq!(s.porad_cis, "136943");
        assert_eq!(s.celk_trzba.halere(), -27000);
    }

    #[test]
    fn parse_storno_and_echo() {
        let r = parse_request(&lines(&["120=2027-01-09T10:15:00", "150=-12,50", "155=7", "999= offline"])).unwrap();
        let Request::Sale(s) = r else { panic!() };
        assert_eq!(s.celk_trzba.halere(), -1250);
        assert_eq!(parse_request(&lines(&["000=V1.00", "999=V1.10 echo"])).unwrap(), Request::Echo);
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
        let r = reply_for(&Outcome::Rejected { code: 4, text: "x".repeat(100) }, &info, Some("w"));
        assert!(r.contains(&"001=997".to_string()));
        assert!(r.iter().filter(|l| l.starts_with("01")).all(|l| l.len() <= 43));
        // A warning never goes with an error (the sale is blocked anyway).
        assert!(!r.iter().any(|l| l.starts_with("101=")));
        let r = reply_for(&Outcome::Queued { reason: "offline".into() }, &info, Some(&"EET ".repeat(15)));
        assert!(r.contains(&format!("101={WARNING_OFFLINE}")));
        assert!(r.contains(&"110=EET EET EET EET EET EET EET EET EET EET".chars().take(43).collect::<String>()));
        assert!(r.iter().any(|l| l.starts_with("111=")));
    }

    #[test]
    fn cp1250_czech() {
        assert_eq!(encode_cp1250("Žluťoučký"), b"\x8Elu\x9Dou\xE8k\xFD");
        assert_eq!(decode_cp1250(b"\x8Elu\x9Dou\xE8k\xFD"), "Žluťoučký");
    }

    /// Fake serial port: scripted input, records output, answers our reply
    /// lines with ACK automatically.
    #[derive(Clone)]
    struct FakePort {
        input: Arc<Mutex<VecDeque<u8>>>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    impl Read for FakePort {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.input.lock().unwrap().pop_front() {
                Some(b) => {
                    buf[0] = b;
                    Ok(1)
                }
                None => Err(std::io::Error::new(ErrorKind::UnexpectedEof, "end of script")),
            }
        }
    }

    impl Write for FakePort {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.lock().unwrap().extend_from_slice(buf);
            // A text frame from the box: the register ACKs it.
            if buf.len() > 7 {
                // The register answers before it sends anything else.
                let mut q = self.input.lock().unwrap();
                for b in build_frame(&[ACK]).into_iter().rev() {
                    q.push_front(b);
                }
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn frames(bytes: &[u8]) -> Vec<String> {
        let mut d = Decoder::default();
        bytes.iter().filter_map(|&b| d.push(b)).filter(|f| f.len() > 1).map(|f| decode_cp1250(&f)).collect()
    }

    #[test]
    fn full_conversation() {
        let mut script = Vec::new();
        for l in ["000=V1.10", "000=V1.00", "999=V1.10 echo"] {
            script.extend(build_frame(l.as_bytes()));
        }
        for l in ["000=V1.00", "120=2027-01-09T10:15:00", "150=81.60", "155=12", "155=12", "999=V1.10 receipt"] {
            script.extend(build_frame(l.as_bytes()));
        }
        let port = FakePort {
            input: Arc::new(Mutex::new(script.into_iter().collect())),
            output: Arc::new(Mutex::new(Vec::new())),
        };
        let out = port.output.clone();
        let info = BoxInfo { release: "openeet test".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None };
        let mut link = QuorionLink::new(
            port,
            info,
            Box::new(|| EchoReply { status: 0, text: vec![] }),
        );
        link.clock = Some(|| Some(NaiveDateTime::parse_from_str("2026-12-11 07:00:00", "%Y-%m-%d %H:%M:%S").unwrap()));
        let sale = link.next_sale().unwrap().unwrap();
        assert_eq!(sale.porad_cis, "12");
        assert_eq!(sale.celk_trzba.halere(), 8160);
        // RPi clock, not the register's 120 value.
        assert_eq!(sale.dat_trzby.to_string(), "2026-12-11 07:00:00");
        let pok = "b3a09b52-7c87-4014-8496-4c7a53cf9e64-ff".to_string();
        link.report(&sale, &Outcome::Confirmed { pok: pok.clone(), test: true, warnings: vec![] }).unwrap();

        let sent = frames(&out.lock().unwrap());
        // Echo reply, then the sale reply.
        assert_eq!(sent[0], "000=openeet test");
        assert_eq!(sent[1], "001=0");
        assert!(sent.contains(&format!("002={pok}")));
        assert_eq!(sent.iter().filter(|l| *l == "999=").count(), 2);
        // Every request line (3 echo incl. the poll, 6 sale incl. the repeat) got an ACK frame.
        let ack = build_frame(&[ACK]);
        let acks = out.lock().unwrap().windows(ack.len()).filter(|w| *w == ack.as_slice()).count();
        assert_eq!(acks, 9);
    }

    /// USB unplug: after close_port the old port object is dropped (its
    /// device file released), reads fail cleanly, and a new port works.
    #[test]
    fn close_port_releases_old_port() {
        struct Tracked(FakePort, Arc<Mutex<bool>>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                *self.1.lock().unwrap() = true;
            }
        }
        impl Read for Tracked {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Tracked {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.write(b)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.0.flush()
            }
        }
        let fake = |lines: &[&str]| {
            let mut script = Vec::new();
            for l in lines {
                script.extend(build_frame(l.as_bytes()));
            }
            FakePort { input: Arc::new(Mutex::new(script.into_iter().collect())), output: Arc::new(Mutex::new(Vec::new())) }
        };
        let dropped = Arc::new(Mutex::new(false));
        let info = BoxInfo { release: "t".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None };
        let mut link = QuorionLink::new(
            Tracked(fake(&[]), dropped.clone()),
            info,
            Box::new(|| EchoReply { status: 0, text: vec![] }),
        )
        .with_register_time();
        link.close_port();
        assert!(*dropped.lock().unwrap(), "old port must be released before reopening");
        assert!(link.next_sale().is_err());
        link.set_port(Tracked(
            fake(&["120=2026-12-12T12:51:00", "150=10.00", "155=7", "999=receipt"]),
            Arc::new(Mutex::new(false)),
        ));
        assert_eq!(link.next_sale().unwrap().unwrap().porad_cis, "7");
    }

    #[test]
    fn device_candidates_keep_configured_first() {
        assert_eq!(device_candidates("/dev/serial/by-id/usb-x-if00"), vec!["/dev/serial/by-id/usb-x-if00"]);
        let c = device_candidates("/dev/ttyACM0");
        assert_eq!(c[0], "/dev/ttyACM0");
        assert!(c[1..].iter().all(|p| p.starts_with("/dev/ttyACM") && p != "/dev/ttyACM0"));
    }

    #[test]
    fn register_retry_keeps_first_rpi_time() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static TICK: AtomicU32 = AtomicU32::new(0);
        fn clock() -> Option<NaiveDateTime> {
            let n = TICK.fetch_add(1, Ordering::SeqCst);
            NaiveDateTime::parse_from_str(&format!("2026-12-11 07:00:{n:02}"), "%Y-%m-%d %H:%M:%S").ok()
        }
        let mut script = Vec::new();
        for n in ["12", "12", "13"] {
            for l in ["120=2026-12-11T07:04:30".to_string(), "150=10.00".into(), format!("155={n}"), "999=receipt".into()] {
                script.extend(build_frame(l.as_bytes()));
            }
        }
        let port = FakePort {
            input: Arc::new(Mutex::new(script.into_iter().collect())),
            output: Arc::new(Mutex::new(Vec::new())),
        };
        let info = BoxInfo { release: "t".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None };
        let mut link = QuorionLink::new(port, info, Box::new(|| EchoReply { status: 0, text: vec![] }));
        link.clock = Some(clock);
        let a = link.next_sale().unwrap().unwrap();
        let b = link.next_sale().unwrap().unwrap();
        let c = link.next_sale().unwrap().unwrap();
        assert_eq!(a.dat_trzby, b.dat_trzby);
        assert_ne!(a.dat_trzby, c.dat_trzby);
    }

    /// A register that answers our reply frames as scripted (ACK, NAK or
    /// silence) and, like a serial port, times out when it has nothing to say.
    #[derive(Clone, Default)]
    struct Register {
        /// Bytes from the register; `None` = it stops sending for longer than LINE_GAP.
        input: Arc<Mutex<VecDeque<Option<u8>>>>,
        output: Arc<Mutex<Vec<u8>>>,
        /// Answer to each of our text frames, in order; ACK once the list is used up.
        answers: Arc<Mutex<VecDeque<Option<u8>>>>,
    }

    impl Register {
        fn send(&self, lines: &[&str]) {
            let mut q = self.input.lock().unwrap();
            for l in lines {
                q.extend(build_frame(l.as_bytes()).into_iter().map(Some));
            }
        }
        fn pause(&self) {
            self.input.lock().unwrap().push_back(None);
        }
        fn replies(&self) -> Vec<String> {
            frames(&self.output.lock().unwrap())
        }
    }

    impl Read for Register {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.input.lock().unwrap().pop_front() {
                Some(Some(b)) => {
                    buf[0] = b;
                    Ok(1)
                }
                Some(None) => {
                    std::thread::sleep(LINE_GAP + Duration::from_millis(50));
                    Err(ErrorKind::TimedOut.into())
                }
                None => {
                    std::thread::sleep(Duration::from_millis(1));
                    Err(ErrorKind::TimedOut.into())
                }
            }
        }
    }

    impl Write for Register {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.lock().unwrap().extend_from_slice(buf);
            if buf.len() > 7 {
                let answer = self.answers.lock().unwrap().pop_front().unwrap_or(Some(ACK));
                if let Some(a) = answer {
                    let mut q = self.input.lock().unwrap();
                    for b in build_frame(&[a]).into_iter().rev() {
                        q.push_front(Some(b));
                    }
                }
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn link_on(reg: &Register) -> QuorionLink<Register> {
        let info = BoxInfo { release: "t".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None };
        QuorionLink::new(reg.clone(), info, Box::new(|| EchoReply { status: 0, text: vec![] })).with_register_time()
    }

    fn confirmed() -> Outcome {
        Outcome::Confirmed { pok: "b3a09b52-7c87-4014-8496-4c7a53cf9e64-ff".into(), test: true, warnings: vec![] }
    }

    /// The register NAKs a reply line (bad CRC on its side): the same line is
    /// sent again, and the rest of the reply follows.
    #[test]
    fn nak_makes_the_line_go_again() {
        let reg = Register::default();
        reg.answers.lock().unwrap().extend([Some(NAK), Some(NAK)]);
        let mut link = link_on(&reg);
        let sale = RegisterSale {
            porad_cis: "1".into(),
            dat_trzby: NaiveDateTime::parse_from_str("2026-12-15 10:00:00", "%Y-%m-%d %H:%M:%S").unwrap(),
            celk_trzba: Amount::from_halere(100).unwrap(),
            id_pokl: None,
            urceno_cerp_zuct: None,
            cerp_zuct: None,
        };
        link.report(&sale, &confirmed()).unwrap();
        let sent = reg.replies();
        let full = reply_for(&confirmed(), &link.info, None);
        assert_eq!(sent[..2], [full[0].clone(), full[0].clone()]);
        assert_eq!(sent[2..], full[..]);
    }

    /// The register stops answering in the middle of our reply (cable pulled):
    /// each line is tried SEND_TRIES times, then the reply is given up and
    /// openeet goes back to listening; it does not hang.
    #[test]
    fn silent_register_does_not_hang_the_reply() {
        let reg = Register::default();
        reg.answers.lock().unwrap().extend([Some(ACK), None, None, None]);
        let mut link = link_on(&reg);
        let sale = RegisterSale {
            porad_cis: "1".into(),
            dat_trzby: NaiveDateTime::parse_from_str("2026-12-15 10:00:00", "%Y-%m-%d %H:%M:%S").unwrap(),
            celk_trzba: Amount::from_halere(100).unwrap(),
            id_pokl: None,
            urceno_cerp_zuct: None,
            cerp_zuct: None,
        };
        let start = Instant::now();
        link.report(&sale, &confirmed()).unwrap();
        assert!(start.elapsed() < ACK_TIMEOUT * (SEND_TRIES as u32 + 2));
        let sent = reg.replies();
        assert_eq!(sent.len(), 1 + SEND_TRIES, "{sent:?}");
        assert!(sent[1..].iter().all(|l| l == "001=0"), "{sent:?}");
        // The next request is served normally.
        reg.send(&["120=2026-12-15T10:01:00", "150=5.00", "155=2", "999=receipt"]);
        assert_eq!(link.next_sale().unwrap().unwrap().porad_cis, "2");
    }

    /// A request that stops before its 999 line (register reset mid-way) is
    /// dropped; the next complete one is served.
    #[test]
    fn cut_off_request_is_dropped() {
        let reg = Register::default();
        reg.send(&["120=2026-12-15T10:00:00", "150=99.00"]);
        reg.pause();
        reg.send(&["120=2026-12-15T10:02:00", "150=5.00", "155=3", "999=receipt"]);
        let s = link_on(&reg).next_sale().unwrap().unwrap();
        assert_eq!(s.porad_cis, "3");
        assert_eq!(s.celk_trzba.halere(), 500);
        assert!(reg.replies().is_empty(), "nothing answered to the cut-off request");
    }

    /// A request openeet cannot use (no receipt number) gets error 997 with
    /// the reason, so the cashier sees it; the link keeps working.
    #[test]
    fn unusable_request_gets_997_and_link_goes_on() {
        let reg = Register::default();
        reg.send(&["120=2026-12-15T10:00:00", "150=5.00", "999=receipt"]);
        reg.send(&["120=2026-12-15T10:02:00", "150=5.00", "155=4", "999=receipt"]);
        let s = link_on(&reg).next_sale().unwrap().unwrap();
        assert_eq!(s.porad_cis, "4");
        let sent = reg.replies();
        assert_eq!(sent[1], "001=997");
        assert!(sent[2].starts_with("010=Chybna data"), "{sent:?}");
        assert_eq!(sent.last().unwrap(), "999=");
    }

    /// The register repeats a line when our ACK got lost: it is used once.
    #[test]
    fn repeated_line_is_used_once() {
        let reg = Register::default();
        reg.send(&["120=2026-12-15T10:00:00", "121=21.00;100.00;21.00", "121=21.00;100.00;21.00", "150=121.00", "155=5", "155=5", "999=receipt"]);
        let s = link_on(&reg).next_sale().unwrap().unwrap();
        assert_eq!(s.porad_cis, "5");
        assert_eq!(s.celk_trzba.halere(), 12100);
    }

    /// Through a real tty (a Linux pseudo-terminal) opened the way the RPi
    /// opens /dev/ttyACM0: raw 8-bit mode (ETX 0x03 must not act as Ctrl+C,
    /// 0x0A/0x0D not translated), read timeouts, ACKs both ways, full reply.
    #[cfg(target_os = "linux")]
    #[test]
    fn sale_over_a_real_tty() {
        use std::fs::File;
        use std::os::fd::FromRawFd;

        let (mut master, mut slave) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        let rc = unsafe {
            libc::openpty(&mut master, &mut slave, name.as_mut_ptr(), std::ptr::null(), std::ptr::null())
        };
        assert_eq!(rc, 0, "openpty failed");
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_str().unwrap().to_string();
        let mut reg = unsafe { File::from_raw_fd(master) };
        let _slave_kept_open = unsafe { File::from_raw_fd(slave) };

        let (port, dev) = open_register(&path, 38400).unwrap();
        assert_eq!(dev, path);
        let box_side = std::thread::spawn(move || {
            let info = BoxInfo { release: "t".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None };
            let mut link =
                QuorionLink::new(port, info, Box::new(|| EchoReply { status: 0, text: vec![] })).with_register_time();
            let sale = link.next_sale().unwrap().unwrap();
            link.report(&sale, &confirmed()).unwrap();
            sale
        });

        let mut dec = Decoder::default();
        let mut next_frame = |reg: &mut File| -> Vec<u8> {
            let mut b = [0u8; 1];
            loop {
                assert_eq!(reg.read(&mut b).unwrap(), 1);
                if let Some(f) = dec.push(b[0]) {
                    return f;
                }
            }
        };
        // Every frame ends in DLE ETX (0x10 0x03): in a non-raw tty 0x03 would be Ctrl+C.
        for l in ["120=2026-12-15T10:00:00", "121=21.00;100.00;21.00", "150=121.00", "155=10", "999=receipt"] {
            reg.write_all(&build_frame(l.as_bytes())).unwrap();
            assert_eq!(next_frame(&mut reg), vec![ACK], "no ACK for {l}");
        }
        let mut reply = Vec::new();
        loop {
            let f = next_frame(&mut reg);
            reg.write_all(&build_frame(&[ACK])).unwrap();
            let line = decode_cp1250(&f);
            let end = line == "999=";
            reply.push(line);
            if end {
                break;
            }
        }
        let sale = box_side.join().unwrap();
        assert_eq!(sale.porad_cis, "10");
        assert_eq!(sale.celk_trzba.halere(), 12100);
        assert_eq!(reply, reply_for(&confirmed(), &BoxInfo { release: "t".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None }, None));
    }

    #[test]
    fn missing_device_is_an_error_not_a_panic() {
        assert!(open_register("/dev/serial/by-id/no-such-register", 38400).is_err());
    }
}
