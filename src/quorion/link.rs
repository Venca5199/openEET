//! The conversation with the register over a serial device.

use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;

use super::frame::{ACK, Decoder, NAK, build_frame, decode_cp1250, encode_cp1250};
use super::messages::{BoxInfo, echo_for, echo_lines, parse_request, reply_for};
use crate::error::{Error, Result};
use crate::model::RegisterSale;
use crate::register::{Event, RegisterLink};
use crate::service::{CashierWarning, Check, Outcome};

/// Waiting for the register's ACK after each reply line (the register waits 5 s per line).
const ACK_TIMEOUT: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(3) };
const SEND_TRIES: usize = 3;
/// A request whose lines stop arriving for this long is dropped.
const LINE_GAP: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(10) };

/// The register link over a serial device (USB CDC or RS232).
///
/// `P` must return `ErrorKind::TimedOut` / `WouldBlock` (or 0 bytes) when no
/// byte arrives within its read timeout; serial ports opened by
/// [`open_serial`] do.
pub struct QuorionLink<P: Read + Write> {
    /// None while disconnected: the device file is released, so a replugged
    /// USB register gets the same /dev/ttyACM number again.
    port: Option<P>,
    dec: Decoder,
    info: BoxInfo,
    /// Sale time source: the RPi clock, because the register's drifts.
    /// `None` = keep the register's time (tests).
    /// Returns None while the RPi clock is not synchronised yet.
    clock: Option<fn() -> Option<NaiveDateTime>>,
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
    /// A link without a port; [`QuorionLink::set_port`] connects it.
    pub fn new(info: BoxInfo) -> Self {
        QuorionLink { port: None, dec: Decoder::default(), info, clock: Some(prague_now) }
    }

    /// Puts a freshly opened port in place.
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

    /// Sends reply lines, each waiting for the register's ACK. Returns whether
    /// the register took them all.
    fn send_lines(&mut self, lines: &[String]) -> Result<bool> {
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
                return Ok(false);
            }
        }
        Ok(true)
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
    fn next(&mut self) -> Result<Option<Event>> {
        loop {
            let lines = self.read_request()?;
            log::info!("quorion: request {}", lines.join(" | "));
            match parse_request(&lines) {
                Ok(Event::Sale(mut s)) => {
                    let t = match self.clock {
                        None => s.dat_trzby,
                        Some(c) => c().unwrap_or_else(|| {
                            log::warn!("quorion: RPi clock not synchronised, using the register's time");
                            s.dat_trzby
                        }),
                    };
                    if t != s.dat_trzby {
                        log::info!("quorion: sale time {} (register said {})", t, s.dat_trzby);
                        s.dat_trzby = t;
                    }
                    return Ok(Some(Event::Sale(s)));
                }
                Ok(Event::Echo) => return Ok(Some(Event::Echo)),
                Err(e) => {
                    log::error!("quorion: cannot use request: {e}");
                    let reply = reply_for(&Outcome::Invalid { text: e.to_string() }, &self.info, None);
                    self.send_lines(&reply)?;
                }
            }
        }
    }

    fn report(&mut self, _: &RegisterSale, outcome: &Outcome, warning: Option<&CashierWarning>) -> Result<bool> {
        self.send_lines(&reply_for(outcome, &self.info, warning))
    }

    fn report_check(&mut self, check: &Result<Check>) -> Result<()> {
        self.send_lines(&echo_lines(&echo_for(check), &self.info))?;
        Ok(())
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
    use crate::model::Amount;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    fn next_sale<P: Read + Write>(link: &mut QuorionLink<P>) -> RegisterSale {
        match link.next().unwrap() {
            Some(Event::Sale(s)) => s,
            e => panic!("expected a sale, got {e:?}"),
        }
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
        let mut link = QuorionLink::new(info);
        link.set_port(port);
        link.clock = Some(|| Some(NaiveDateTime::parse_from_str("2026-12-11 07:00:00", "%Y-%m-%d %H:%M:%S").unwrap()));
        assert_eq!(link.next().unwrap(), Some(Event::Echo));
        link.report_check(&Ok(Check::Valid { warnings: vec![] })).unwrap();
        let sale = next_sale(&mut link);
        assert_eq!(sale.porad_cis, "12");
        assert_eq!(sale.celk_trzba.halere(), 8160);
        // RPi clock, not the register's 120 value.
        assert_eq!(sale.dat_trzby.to_string(), "2026-12-11 07:00:00");
        let pok = "b3a09b52-7c87-4014-8496-4c7a53cf9e64-ff".to_string();
        link.report(&sale, &Outcome::Confirmed { pok: pok.clone(), test: true, warnings: vec![] }, None).unwrap();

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

    /// After a boot without internet the RPi clock is wrong, so the register's
    /// time counts; from the first sync on it is the RPi's.
    #[test]
    fn register_time_counts_until_the_rpi_clock_is_synchronised() {
        let reg = Register::default();
        reg.send(&["120=2026-12-15T10:00:00", "150=5.00", "155=1", "999=receipt"]);
        reg.send(&["120=2026-12-15T10:05:00", "150=5.00", "155=2", "999=receipt"]);
        let mut link = link_on(&reg);
        link.clock = Some(|| None);
        assert_eq!(next_sale(&mut link).dat_trzby.to_string(), "2026-12-15 10:00:00");
        link.clock = Some(|| Some("2026-12-15T10:00:30".parse().unwrap()));
        assert_eq!(next_sale(&mut link).dat_trzby.to_string(), "2026-12-15 10:00:30");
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
        let mut link = QuorionLink::new(info).with_register_time();
        link.set_port(Tracked(fake(&[]), dropped.clone()));
        link.close_port();
        assert!(*dropped.lock().unwrap(), "old port must be released before reopening");
        assert!(link.next().is_err());
        link.set_port(Tracked(
            fake(&["120=2026-12-12T12:51:00", "150=10.00", "155=7", "999=receipt"]),
            Arc::new(Mutex::new(false)),
        ));
        assert_eq!(next_sale(&mut link).porad_cis, "7");
    }

    #[test]
    fn device_candidates_keep_configured_first() {
        assert_eq!(device_candidates("/dev/serial/by-id/usb-x-if00"), vec!["/dev/serial/by-id/usb-x-if00"]);
        let c = device_candidates("/dev/ttyACM0");
        assert_eq!(c[0], "/dev/ttyACM0");
        assert!(c[1..].iter().all(|p| p.starts_with("/dev/ttyACM") && p != "/dev/ttyACM0"));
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
        let mut link = QuorionLink::new(info).with_register_time();
        link.set_port(reg.clone());
        link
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
        link.report(&sale, &confirmed(), None).unwrap();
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
        assert!(!link.report(&sale, &confirmed(), None).unwrap());
        assert!(start.elapsed() < ACK_TIMEOUT * (SEND_TRIES as u32 + 2));
        let sent = reg.replies();
        assert_eq!(sent.len(), 1 + SEND_TRIES, "{sent:?}");
        assert!(sent[1..].iter().all(|l| l == "001=0"), "{sent:?}");
        // The next request is served normally.
        reg.send(&["120=2026-12-15T10:01:00", "150=5.00", "155=2", "999=receipt"]);
        assert_eq!(next_sale(&mut link).porad_cis, "2");
    }

    /// A request that stops before its 999 line (register reset mid-way) is
    /// dropped; the next complete one is served.
    #[test]
    fn cut_off_request_is_dropped() {
        let reg = Register::default();
        reg.send(&["120=2026-12-15T10:00:00", "150=99.00"]);
        reg.pause();
        reg.send(&["120=2026-12-15T10:02:00", "150=5.00", "155=3", "999=receipt"]);
        let s = next_sale(&mut link_on(&reg));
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
        let s = next_sale(&mut link_on(&reg));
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
        let s = next_sale(&mut link_on(&reg));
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
            let mut link = QuorionLink::new(info).with_register_time();
            link.set_port(port);
            let sale = next_sale(&mut link);
            link.report(&sale, &confirmed(), None).unwrap();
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
