//! Connection to the cash register (two-way).
//!
//! Everything specific to one kind of register goes behind [`RegisterLink`]:
//! the link delivers sales and passes the EET outcome back, so the register
//! can show it to the cashier. The Quorion QMP 2000 is in [`crate::quorion`].
//!
//! [`LineLink`] is a simple text protocol over any byte stream, for tests and
//! for registers that can send a line of text.

use std::io::{BufRead, Write};

use chrono::NaiveDateTime;

use crate::error::{Error, Result};
use crate::model::{Amount, RegisterSale};
use crate::service::{CashierWarning, Check, Outcome};

/// What the register wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Sale(RegisterSale),
    /// Test the whole way to EET without recording anything.
    Echo,
}

/// What a register driver must provide.
pub trait RegisterLink {
    /// Blocks until the register wants something. `Ok(None)` = link closed.
    fn next(&mut self) -> Result<Option<Event>>;

    /// Sends the EET result for `sale` back to the register, with a warning
    /// for the cashier that must not block the sale. Returns whether the
    /// register took the whole answer; if not, it reports the sale again.
    fn report(&mut self, sale: &RegisterSale, outcome: &Outcome, warning: Option<&CashierWarning>) -> Result<bool>;

    /// Answers [`Event::Echo`].
    fn report_check(&mut self, check: &Result<Check>) -> Result<()>;
}

/// Line protocol, one message per line, fields separated by `|`.
///
/// Register → bridge:
/// `SALE|<porad_cis>|<YYYY-MM-DD HH:MM:SS>|<amount>[|<id_pokl>[|<urceno_cerp_zuct>[|<cerp_zuct>]]]`
/// (amount in CZK, dot or comma, negative for storno; empty optional fields allowed)
///
/// Bridge → register:
/// `OK|<porad_cis>|<POK>[|TEST]`, `QUEUED|<porad_cis>|<reason>`,
/// `ERR|<porad_cis>|<code>|<text>`, `INVALID|<porad_cis>|<text>`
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
        Outcome::Invalid { text } => format!("INVALID|{n}|{text}"),
    }
}

impl<R: BufRead, W: Write> RegisterLink for LineLink<R, W> {
    fn next(&mut self) -> Result<Option<Event>> {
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
                Ok(s) => return Ok(Some(Event::Sale(s))),
                Err(e) => self.pending_garbage = Some(e.to_string()),
            }
        }
    }

    fn report(&mut self, sale: &RegisterSale, outcome: &Outcome, _: Option<&CashierWarning>) -> Result<bool> {
        self.write_line(&format_outcome(sale, outcome)).map(|()| true)
    }

    /// The line protocol has no echo request, so there is nothing to answer.
    fn report_check(&mut self, _: &Result<Check>) -> Result<()> {
        Ok(())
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
            let Some(Event::Sale(s)) = link.next().unwrap() else { panic!() };
            assert_eq!(s.celk_trzba.to_string(), "-121.00");
            link.report(&s, &Outcome::Queued { reason: "offline".into() }, None).unwrap();
            assert!(link.next().unwrap().is_none());
        }
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("INVALID||"));
        assert!(out.contains("QUEUED|1|offline\n"));
    }
}
