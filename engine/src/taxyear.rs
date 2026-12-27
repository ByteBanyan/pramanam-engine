//! Tax years per jurisdiction. Store dates; derive years here, in code.
//!
//! - India: 1 Apr – 31 Mar. Years starting before 1 Apr 2026 are financial years under the
//!   Income-tax Act 1961 (FY 2025-26 / AY 2026-27 is the last). From 1 Apr 2026 the Income-tax
//!   Act 2025 uses a single "tax year" (2026-27 onward).
//! - United States, Canada: calendar year.

use std::fmt;

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
pub enum Jurisdiction {
    India,
    UnitedStates,
    Canada,
}

impl Jurisdiction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Jurisdiction::India => "IN",
            Jurisdiction::UnitedStates => "US",
            Jurisdiction::Canada => "CA",
        }
    }

    pub fn from_id(s: &str) -> Option<Jurisdiction> {
        match s {
            "IN" => Some(Jurisdiction::India),
            "US" => Some(Jurisdiction::UnitedStates),
            "CA" => Some(Jurisdiction::Canada),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Jurisdiction::India => "India",
            Jurisdiction::UnitedStates => "United States",
            Jurisdiction::Canada => "Canada",
        }
    }
}

/// First Indian year governed by the Income-tax Act 2025.
const INDIA_ACT_2025_FIRST_YEAR: i32 = 2026;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
pub enum TaxYear {
    /// India, Income-tax Act 1961: financial year starting 1 Apr `start_year`.
    IndiaFinancialYear { start_year: i32 },
    /// India, Income-tax Act 2025: tax year starting 1 Apr `start_year`.
    IndiaTaxYear { start_year: i32 },
    /// Calendar year (US, Canada).
    Calendar {
        jurisdiction: Jurisdiction,
        year: i32,
    },
}

impl TaxYear {
    /// The tax year that `date` falls in for `jurisdiction`.
    pub fn containing(jurisdiction: Jurisdiction, date: NaiveDate) -> Self {
        match jurisdiction {
            Jurisdiction::India => {
                let start_year = if date.month() >= 4 {
                    date.year()
                } else {
                    date.year() - 1
                };
                if start_year >= INDIA_ACT_2025_FIRST_YEAR {
                    TaxYear::IndiaTaxYear { start_year }
                } else {
                    TaxYear::IndiaFinancialYear { start_year }
                }
            }
            Jurisdiction::UnitedStates | Jurisdiction::Canada => TaxYear::Calendar {
                jurisdiction,
                year: date.year(),
            },
        }
    }

    pub fn jurisdiction(&self) -> Jurisdiction {
        match self {
            TaxYear::IndiaFinancialYear { .. } | TaxYear::IndiaTaxYear { .. } => {
                Jurisdiction::India
            }
            TaxYear::Calendar { jurisdiction, .. } => *jurisdiction,
        }
    }

    /// First and last day, inclusive.
    pub fn bounds(&self) -> (NaiveDate, NaiveDate) {
        let ymd = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).expect("valid fixed date");
        match *self {
            TaxYear::IndiaFinancialYear { start_year } | TaxYear::IndiaTaxYear { start_year } => {
                (ymd(start_year, 4, 1), ymd(start_year + 1, 3, 31))
            }
            TaxYear::Calendar { year, .. } => (ymd(year, 1, 1), ymd(year, 12, 31)),
        }
    }

    pub fn contains(&self, date: NaiveDate) -> bool {
        let (a, b) = self.bounds();
        a <= date && date <= b
    }
}

impl fmt::Display for TaxYear {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let short = |y: i32| (y + 1).rem_euclid(100);
        match *self {
            TaxYear::IndiaFinancialYear { start_year: y } => write!(
                f,
                "FY {y}-{:02} (AY {}-{:02})",
                short(y),
                y + 1,
                short(y + 1)
            ),
            TaxYear::IndiaTaxYear { start_year: y } => write!(f, "Tax year {y}-{:02}", short(y)),
            TaxYear::Calendar { year, .. } => write!(f, "{year}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn india_boundaries() {
        let ty = |date| TaxYear::containing(Jurisdiction::India, date).to_string();
        assert_eq!(ty(d(2023, 3, 31)), "FY 2022-23 (AY 2023-24)");
        assert_eq!(ty(d(2023, 4, 1)), "FY 2023-24 (AY 2024-25)");
        assert_eq!(ty(d(2026, 3, 31)), "FY 2025-26 (AY 2026-27)");
        assert_eq!(ty(d(2026, 4, 1)), "Tax year 2026-27");
        assert_eq!(ty(d(2099, 6, 1)), "Tax year 2099-00");
    }

    #[test]
    fn same_date_different_years() {
        let date = d(2024, 2, 15);
        let india = TaxYear::containing(Jurisdiction::India, date);
        let us = TaxYear::containing(Jurisdiction::UnitedStates, date);
        assert_eq!(india.to_string(), "FY 2023-24 (AY 2024-25)");
        assert_eq!(us.to_string(), "2024");
        assert!(india.contains(date) && us.contains(date));
        assert_eq!(india.bounds(), (d(2023, 4, 1), d(2024, 3, 31)));
    }
}
