//! Data types for one EET 2.0 sale and their validation against the
//! official schema (EETXMLSchema.xsd, interface version 4.1).

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone};
use chrono_tz::Europe::Prague;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

use crate::error::{Error, Result};

/// Amount in CZK stored as haléře (1/100 CZK).
///
/// The schema allows −99 999 999.99 to 99 999 999.99, always with exactly
/// two decimals, and forbids "-0.00".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Amount(i64);

impl Amount {
    pub const MAX_HALERE: i64 = 9_999_999_999;

    pub fn from_halere(h: i64) -> Result<Self> {
        if h.abs() > Self::MAX_HALERE {
            return Err(Error::Invalid(format!("amount {h} haléřů is out of range")));
        }
        Ok(Amount(h))
    }

    pub fn halere(self) -> i64 {
        self.0
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let a = self.0.unsigned_abs();
        write!(f, "{sign}{}.{:02}", a / 100, a % 100)
    }
}

impl FromStr for Amount {
    type Err = Error;

    /// Accepts "123", "123.4", "123.45", "-5,50" (comma or dot).
    fn from_str(s: &str) -> Result<Self> {
        let bad = || Error::Invalid(format!("invalid amount '{s}'"));
        let t = s.trim().replace(',', ".");
        let (neg, t) = match t.strip_prefix('-') {
            Some(r) => (true, r.to_string()),
            None => (false, t),
        };
        let (int, frac) = match t.split_once('.') {
            Some((i, f)) => (i, f),
            None => (t.as_str(), ""),
        };
        if int.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        if frac.len() > 2 || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let int: i64 = int.parse().map_err(|_| bad())?;
        let frac: i64 = if frac.is_empty() {
            0
        } else {
            format!("{frac:0<2}").parse().map_err(|_| bad())?
        };
        let h = int.checked_mul(100).and_then(|v| v.checked_add(frac)).ok_or_else(bad)?;
        Amount::from_halere(if neg { -h } else { h })
    }
}

/// Fixed identity of this cash register, taken from configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterIdentity {
    /// Taxpayer's EIČ (DIČ), e.g. "CZ12345678". Must match the certificate CN.
    pub eic_popl: String,
    /// Evidence unit (provozovna) number assigned in DIS+.
    pub id_jednotky: u32,
    /// Cash register designation, unique within the evidence unit.
    pub id_pokl: String,
    /// EIČ of the delegating taxpayer, only for delegated recording (§ 10 ZoET).
    pub eic_poverujiciho: Option<String>,
    /// Sale is income of several taxpayers recorded by one delegate.
    pub povereni_vice_popl: bool,
}

/// One sale as reported by the cash register.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterSale {
    /// Receipt / sequential number (porad_cis), 1–25 chars.
    pub porad_cis: String,
    /// Local time of payment as shown by the register (Czech local time).
    pub dat_trzby: NaiveDateTime,
    /// Total actually received, incl. VAT. Negative for storno / return.
    pub celk_trzba: Amount,
    /// Overrides the configured id_pokl when the register reports its own number.
    pub id_pokl: Option<String>,
    /// Part of the payment that tops up a prepaid instrument.
    pub urceno_cerp_zuct: Option<Amount>,
    /// Part of the payment drawn from a prepaid instrument.
    pub cerp_zuct: Option<Amount>,
}

/// The Data part of an EET message, fully resolved and validated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleData {
    pub eic_popl: String,
    pub eic_poverujiciho: Option<String>,
    pub povereni_vice_popl: bool,
    pub id_jednotky: u32,
    pub id_pokl: String,
    pub porad_cis: String,
    /// Already formatted as `YYYY-MM-DDThh:mm:ss±hh:mm`.
    pub dat_trzby: String,
    pub celk_trzba: Amount,
    pub urceno_cerp_zuct: Option<Amount>,
    pub cerp_zuct: Option<Amount>,
}

impl SaleData {
    pub fn new(identity: &RegisterIdentity, sale: &RegisterSale) -> Result<Self> {
        let dat_trzby = format_datetime(&prague_time(sale.dat_trzby)?);
        let data = SaleData {
            eic_popl: identity.eic_popl.clone(),
            eic_poverujiciho: identity.eic_poverujiciho.clone(),
            povereni_vice_popl: identity.povereni_vice_popl,
            id_jednotky: identity.id_jednotky,
            id_pokl: sale.id_pokl.clone().unwrap_or_else(|| identity.id_pokl.clone()),
            porad_cis: sale.porad_cis.clone(),
            dat_trzby,
            celk_trzba: sale.celk_trzba,
            urceno_cerp_zuct: sale.urceno_cerp_zuct,
            cerp_zuct: sale.cerp_zuct,
        };
        data.validate()?;
        Ok(data)
    }

    pub fn validate(&self) -> Result<()> {
        validate_eic(&self.eic_popl, "eic_popl")?;
        if let Some(e) = &self.eic_poverujiciho {
            validate_eic(e, "eic_poverujiciho")?;
        }
        if !(1..=999_999_999).contains(&self.id_jednotky) {
            return Err(Error::Invalid("id_jednotky must be 1–999999999".into()));
        }
        validate_ident(&self.id_pokl, 20, "id_pokl")?;
        validate_ident(&self.porad_cis, 25, "porad_cis")?;
        Ok(())
    }
}

/// `^CZ[0-9]{8,10}$`
pub fn validate_eic(s: &str, field: &str) -> Result<()> {
    let ok = s.len() >= 10
        && s.len() <= 12
        && s.starts_with("CZ")
        && s[2..].bytes().all(|b| b.is_ascii_digit());
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(format!("{field} '{s}' must be CZ followed by 8–10 digits")))
    }
}

/// `^[0-9a-zA-Z\.,:;/#\-_ ]{1,max}$`
pub fn validate_ident(s: &str, max: usize, field: &str) -> Result<()> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || ".,:;/#-_ ".contains(c);
    if s.is_empty() || s.chars().count() > max || !s.chars().all(allowed) {
        return Err(Error::Invalid(format!(
            "{field} '{s}' must be 1–{max} characters of 0-9 a-z A-Z . , : ; / # - _ and space"
        )));
    }
    Ok(())
}

/// Interprets a register's local time as Europe/Prague time.
/// In the autumn DST overlap the earlier (summer time) instant is used.
/// A time in the spring gap (02:00–02:59, clock not yet moved forward) is
/// read as winter time (+01:00), which is the instant the register meant;
/// refusing it would block the sale.
pub fn prague_time(t: NaiveDateTime) -> Result<DateTime<FixedOffset>> {
    if let Some(dt) = Prague.from_local_datetime(&t).earliest() {
        return Ok(dt.fixed_offset());
    }
    let winter = FixedOffset::east_opt(3600).expect("+01:00");
    winter
        .from_local_datetime(&t)
        .single()
        .ok_or_else(|| Error::Invalid(format!("{t} does not exist in Czech local time")))
}

/// Formats as the schema wants: `2027-01-09T04:25:28+01:00`.
pub fn format_datetime<Tz: TimeZone>(t: &DateTime<Tz>) -> String
where
    Tz::Offset: fmt::Display,
{
    t.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// Current time in Prague, formatted for `dat_odesl`.
pub fn now_prague() -> String {
    format_datetime(&chrono::Utc::now().with_timezone(&Prague))
}

#[cfg(test)]
mod dst_tests {
    use super::*;

    #[test]
    fn spring_gap_time_is_read_as_winter_time() {
        let t = NaiveDateTime::parse_from_str("2027-03-28 02:30:00", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(format_datetime(&prague_time(t).unwrap()), "2027-03-28T02:30:00+01:00");
        let t = NaiveDateTime::parse_from_str("2027-03-28 03:30:00", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(format_datetime(&prague_time(t).unwrap()), "2027-03-28T03:30:00+02:00");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amount_format() {
        assert_eq!(Amount::from_halere(0).unwrap().to_string(), "0.00");
        assert_eq!(Amount::from_halere(5).unwrap().to_string(), "0.05");
        assert_eq!(Amount::from_halere(-5).unwrap().to_string(), "-0.05");
        assert_eq!(Amount::from_halere(-12100).unwrap().to_string(), "-121.00");
        assert_eq!(Amount::from_halere(18858000).unwrap().to_string(), "188580.00");
        assert_eq!(Amount::from_halere(9_999_999_999).unwrap().to_string(), "99999999.99");
        assert!(Amount::from_halere(10_000_000_000).is_err());
    }

    #[test]
    fn amount_parse() {
        assert_eq!("81.6".parse::<Amount>().unwrap().halere(), 8160);
        assert_eq!("82".parse::<Amount>().unwrap().halere(), 8200);
        assert_eq!("-24,00".parse::<Amount>().unwrap().halere(), -2400);
        assert_eq!("-0".parse::<Amount>().unwrap().to_string(), "0.00");
        assert!("1.234".parse::<Amount>().is_err());
        assert!("abc".parse::<Amount>().is_err());
        assert!("".parse::<Amount>().is_err());
    }

    #[test]
    fn eic_rules() {
        assert!(validate_eic("CZ00000019", "x").is_ok());
        assert!(validate_eic("CZ0000000000", "x").is_ok());
        assert!(validate_eic("CZ1234567", "x").is_err());
        assert!(validate_eic("SK00000019", "x").is_err());
        assert!(validate_eic("CZ12345678901", "x").is_err());
    }

    #[test]
    fn ident_rules() {
        assert!(validate_ident("00/2224/SO57", 25, "x").is_ok());
        assert!(validate_ident("", 25, "x").is_err());
        assert!(validate_ident("č123", 25, "x").is_err());
        assert!(validate_ident(&"1".repeat(21), 20, "x").is_err());
    }

    #[test]
    fn prague_offsets() {
        let winter = NaiveDateTime::parse_from_str("2027-01-09 04:25:28", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(format_datetime(&prague_time(winter).unwrap()), "2027-01-09T04:25:28+01:00");
        let summer = NaiveDateTime::parse_from_str("2027-07-09 12:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(format_datetime(&prague_time(summer).unwrap()), "2027-07-09T12:00:00+02:00");
    }
}
