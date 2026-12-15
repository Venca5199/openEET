//! Connection to the cash register (two-way).
//!
//! The real Quorion QMP 2000 RS232 protocol is not known yet. Everything
//! register-specific goes behind [`RegisterLink`]: the link delivers sales
//! and receives the EET outcome for each one, so the register can show
//! acceptance, "queued" or an error to the cashier.
//!
//! [`LineLink`] is a simple text protocol over any byte stream (stdin/stdout,
//! a TCP socket, or later a serial port). It is useful for testing now and
//! can serve as a fallback; the Quorion driver will be a second
//! implementation of the same trait.

use std::io::{BufRead, Write};

use chrono::NaiveDateTime;

use crate::error::{Error, Result};
use crate::model::{Amount, RegisterSale};
use crate::service::Outcome;

/// What a register driver must provide.
pub trait RegisterLink {
    /// Blocks until the register reports the next sale. `Ok(None)` = link closed.
    fn next_sale(&mut self) -> Result<Option<RegisterSale>>;

    /// Sends the EET result for `sale` back to the register.
    fn report(&mut self, sale: &RegisterSale, outcome: &Outcome) -> Result<()>;

    /// Called when a line/frame from the register could not be understood.
    fn report_garbage(&mut self, _why: &str) -> Result<()> {
        Ok(())
    }
}

/// Line protocol, one message per line, fields separated by `|`.
///
/// Register → bridge:
/// `SALE|<porad_cis>|<YYYY-MM-DD HH:MM:SS>|<amount>[|<id_pokl>[|<urceno_cerp_zuct>[|<cerp_zuct>]]]`
/// (amount in CZK, dot or comma, negative for storno; empty optional fields allowed)
///
/// Bridge → register:
/// `OK|<porad_cis>|<POK>[|TEST]`, `QUEUED|<porad_cis>|<reason>`,
/// `ERR|<porad_cis>|<code>|<text>`, `INVALID|<porad_cis>|<text>`, `CHECK|<porad_cis>`
pub struct LineLink<R: BufRead, W: Write> {
    reader: R,
    writer: W,
    pending_garbage: Option<String>,
}

impl<R: BufRead, W: Write> LineLink<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        LineLink { reader, writer, pending_garbage: None }
    }

    fn write_line(&mut self, s: &str) -> Result<()> {
        writeln!(self.writer, "{}", s.replace(['\r', '\n'], " "))?;
        self.writer.flush()?;
        Ok(())
    }
}

pub fn parse_sale_line(line: &str) -> Result<RegisterSale> {
    let f: Vec<&str> = line.trim().split('|').collect();
    if f.first() != Some(&"SALE") || f.len() < 4 {
        return Err(Error::Invalid(format!("expected SALE|number|time|amount, got '{line}'")));
    }
    let dat_trzby = NaiveDateTime::parse_from_str(f[2].trim(), "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(f[2].trim(), "%Y-%m-%dT%H:%M:%S"))
        .map_err(|_| Error::Invalid(format!("bad time '{}'", f[2])))?;
    let opt = |i: usize| f.get(i).map(|s| s.trim()).filter(|s| !s.is_empty());
    let opt_amount = |i: usize| opt(i).map(|s| s.parse::<Amount>()).transpose();
    Ok(RegisterSale {
        porad_cis: f[1].trim().to_string(),
        dat_trzby,
        celk_trzba: f[3].parse()?,
        id_pokl: opt(4).map(str::to_string),
        urceno_cerp_zuct: opt_amount(5)?,
        cerp_zuct: opt_amount(6)?,
    })
}

pub fn format_outcome(sale: &RegisterSale, o: &Outcome) -> String {
    let n = &sale.porad_cis;
    match o {
        Outcome::Confirmed { pok, test, .. } => {
            if *test {
                format!("OK|{n}|{pok}|TEST")
            } else {
                format!("OK|{n}|{pok}")
            }
        }
        Outcome::Queued { reason } => format!("QUEUED|{n}|{reason}"),
        Outcome::Rejected { code, text } => format!("ERR|{n}|{code}|{text}"),
        Outcome::Verified { .. } => format!("CHECK|{n}"),
        Outcome::Invalid { text } => format!("INVALID|{n}|{text}"),
    }
}

impl<R: BufRead, W: Write> RegisterLink for LineLink<R, W> {
    fn next_sale(&mut self) -> Result<Option<RegisterSale>> {
        loop {
            if let Some(g) = self.pending_garbage.take() {
                self.write_line(&format!("INVALID||{g}"))?;
            }
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                return Ok(None);
            }
            if line.trim().is_empty() {
                continue;
            }
            match parse_sale_line(&line) {
                Ok(s) => return Ok(Some(s)),
                Err(e) => self.pending_garbage = Some(e.to_string()),
            }
        }
    }

    fn report(&mut self, sale: &RegisterSale, outcome: &Outcome) -> Result<()> {
        let l = format_outcome(sale, outcome);
        self.write_line(&l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic() {
        let s = parse_sale_line("SALE|00/2224|2027-01-09 04:25:28|81,60\n").unwrap();
        assert_eq!(s.porad_cis, "00/2224");
        assert_eq!(s.celk_trzba.halere(), 8160);
        assert!(s.id_pokl.is_none());
    }

    #[test]
    fn parse_optional() {
        let s = parse_sale_line("SALE|7|2027-01-09T04:25:28|1050|K2|1000|").unwrap();
        assert_eq!(s.id_pokl.as_deref(), Some("K2"));
        assert_eq!(s.urceno_cerp_zuct.unwrap().halere(), 100000);
        assert!(s.cerp_zuct.is_none());
    }

    #[test]
    fn reject_garbage() {
        assert!(parse_sale_line("HELLO").is_err());
        assert!(parse_sale_line("SALE|1|yesterday|5").is_err());
    }

    #[test]
    fn line_link_roundtrip() {
        let input = b"junk\nSALE|1|2027-01-09 10:00:00|-121\n".as_slice();
        let mut out = Vec::new();
        {
            let mut link = LineLink::new(input, &mut out);
            let s = link.next_sale().unwrap().unwrap();
            assert_eq!(s.celk_trzba.to_string(), "-121.00");
            link.report(&s, &Outcome::Queued { reason: "offline".into() }).unwrap();
            assert!(link.next_sale().unwrap().is_none());
        }
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("INVALID||"));
        assert!(out.contains("QUEUED|1|offline\n"));
    }
}
