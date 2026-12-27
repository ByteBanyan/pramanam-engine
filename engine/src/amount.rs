//! Money amounts: kept exactly as printed, plus a parsed decimal and the document's currency.
//! Currencies are never converted in stored facts.

use std::fmt;
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// ISO 4217 code, e.g. `INR`, `USD`, `CAD`.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Currency(String);

impl Currency {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Currency {
    type Err = AmountError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase()) {
            Ok(Self(s.to_owned()))
        } else {
            Err(AmountError::Currency(s.to_owned()))
        }
    }
}

impl TryFrom<String> for Currency {
    type Error = AmountError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Currency> for String {
    fn from(c: Currency) -> String {
        c.0
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Amount {
    /// Exactly as it appears in the document.
    pub printed: String,
    pub value: Decimal,
    pub currency: Currency,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AmountError {
    #[error("not an ISO 4217 currency code: {0:?}")]
    Currency(String),
    #[error("cannot read an amount from {0:?}")]
    Unreadable(String),
}

/// Symbols and codes that may prefix a printed amount. Longest first.
const PREFIXES: &[&str] = &[
    "US$", "C$", "CA$", "Rs.", "Rs", "INR", "USD", "CAD", "₹", "$",
];

impl Amount {
    /// Parse a printed amount such as `₹1,23,456.78`, `$1,234.50`, `(500.00)` or `-12`.
    ///
    /// The currency comes from the document context, not the printed symbol: a `$` cannot tell
    /// USD from CAD. Debit/credit markers (`Dr`, `Cr`) are rejected here because their sign
    /// depends on the account type; callers decide that explicitly.
    pub fn parse(printed: &str, currency: Currency) -> Result<Self, AmountError> {
        let err = || AmountError::Unreadable(printed.to_owned());
        let mut s = printed.trim();
        let mut negative = false;

        if let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            negative = true;
            s = inner.trim();
        }
        if let Some(rest) = s.strip_prefix('-') {
            if negative {
                return Err(err());
            }
            negative = true;
            s = rest.trim_start();
        }
        for p in PREFIXES {
            if let Some(rest) = s.strip_prefix(p) {
                s = rest.trim_start();
                break;
            }
        }
        if !negative {
            if let Some(rest) = s.strip_prefix('-') {
                negative = true;
                s = rest;
            }
        }

        // French-speaking Canada prints "1 234,56 $": a comma before exactly two last digits.
        let french = (currency.as_str() == "CAD")
            .then(|| french_canadian(s))
            .flatten();
        let s = french.as_deref().unwrap_or(s);

        let (int_part, frac_part) = match s.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (s, None),
        };
        if int_part.is_empty() || !valid_grouping(int_part) {
            return Err(err());
        }
        if let Some(f) = frac_part {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err(err());
            }
        }
        let mut digits: String = int_part.chars().filter(|c| *c != ',').collect();
        if let Some(f) = frac_part {
            digits.push('.');
            digits.push_str(f);
        }
        let mut value = Decimal::from_str_exact(&digits).map_err(|_| err())?;
        if negative {
            value.set_sign_negative(true);
        }
        Ok(Self {
            printed: printed.to_owned(),
            value,
            currency,
        })
    }
}

/// "1 234,56 $" as "1234.56"; `None` for anything printed another way.
fn french_canadian(s: &str) -> Option<String> {
    let s = s.trim_end_matches('$').trim_end();
    let (whole, cents) = s.split_once(',')?;
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    let groups: Vec<&str> = whole.split(char::is_whitespace).collect();
    let grouped =
        groups.len() == 1 || (groups[0].len() <= 3 && groups[1..].iter().all(|g| g.len() == 3));
    (cents.len() == 2 && digits(cents) && grouped && groups.iter().all(|g| digits(g)))
        .then(|| format!("{}.{cents}", groups.concat()))
}

/// Digits with optional thousands separators: western (`1,234,567`) or Indian (`12,34,567`).
fn valid_grouping(s: &str) -> bool {
    if !s.bytes().all(|b| b.is_ascii_digit() || b == b',') {
        return false;
    }
    if !s.contains(',') {
        return true;
    }
    let groups: Vec<&str> = s.split(',').collect();
    let (first, rest) = groups
        .split_first()
        .expect("split yields at least one group");
    let (last, middle) = rest.split_last().expect("contains a comma");
    if first.is_empty() || first.len() > 3 || last.len() != 3 {
        return false;
    }
    let western = first.len() <= 3 && middle.iter().all(|g| g.len() == 3);
    let indian = first.len() <= 2 && middle.iter().all(|g| g.len() == 2);
    western || indian
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inr() -> Currency {
        "INR".parse().unwrap()
    }

    fn val(s: &str) -> String {
        Amount::parse(s, inr()).unwrap().value.to_string()
    }

    #[test]
    fn canadian_french_amounts_are_read_only_as_canadian_dollars() {
        let cad: Currency = "CAD".parse().unwrap();
        let v = |s: &str| {
            Amount::parse(s, cad.clone())
                .ok()
                .map(|a| a.value.to_string())
        };
        for (printed, value) in [
            ("1 234,56 $", "1234.56"),
            ("1\u{a0}234,56", "1234.56"),
            ("1234,56", "1234.56"),
            ("-12,00", "-12.00"),
            ("$1,234.56", "1234.56"),
            ("1,234", "1234"),
        ] {
            assert_eq!(v(printed).as_deref(), Some(value), "{printed}");
        }
        assert_eq!(v("12 34,56"), None);
        assert!(Amount::parse("1234,56", inr()).is_err());
    }

    #[test]
    fn parses_common_forms() {
        assert_eq!(val("₹1,23,456.78"), "123456.78");
        assert_eq!(val("Rs. 12,34,567"), "1234567");
        assert_eq!(val("$1,234,567.00"), "1234567.00");
        assert_eq!(val("(500.00)"), "-500.00");
        assert_eq!(val("-12"), "-12");
        assert_eq!(val("₹ -0.50"), "-0.50");
        assert_eq!(val("999"), "999");
    }

    #[test]
    fn keeps_printed_text() {
        let a = Amount::parse(" ₹1,000.00 ", inr()).unwrap();
        assert_eq!(a.printed, " ₹1,000.00 ");
        assert_eq!(a.currency.as_str(), "INR");
    }

    #[test]
    fn rejects_ambiguous_or_broken() {
        for s in [
            "", "1,00", "1,,000", "12.3.4", "1,234Cr", "500 Dr", "abc", "--5", "1.",
        ] {
            assert!(Amount::parse(s, inr()).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn currency_codes() {
        assert!("usd".parse::<Currency>().is_err());
        assert!("CAD".parse::<Currency>().is_ok());
    }
}
