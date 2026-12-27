//! Layout twins: a document's layout with made-up values, for people who want to contribute a
//! layout without giving away their document.
//!
//! The rule is "replace unless known": a word is kept only when it belongs to a phrase forms
//! print (`twin_phrases.txt` and the packs' labels and titles). Every other word, number, date
//! and identifier is made up, from random numbers and never from the original value. Pictures,
//! file details and the file's name are never read. Nothing here writes or sends anything.
//!
//! Where a statement's rows were read and add up, the made-up amounts add up too.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use base64::Engine as _;
use chrono::{Datelike, NaiveDate};
use regex::Regex;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::pack::Packs;
use crate::pdf::PageText;
use crate::read::{DateOrder, Reading};
use crate::taxyear::Jurisdiction;

/// The format of a [`Twin`] as JSON.
pub const FORMAT: &str = "pramanam-layout/1";
/// Pages used: a layout repeats after that, and more pages only say more about the person.
pub const MAX_PAGES: usize = 3;

#[derive(Debug, thiserror::Error)]
pub enum TwinError {
    #[error("identity documents (passports, licences, identity cards) can't be contributed")]
    Identity,
    #[error("page {0} has no text of its own (a scan); only PDFs with text work for now")]
    NoText(u32),
    #[error("something from the original kept coming back, so no twin was made")]
    Leak,
    #[error("no random numbers from the system: {0}")]
    Random(String),
}

/// What a piece of text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    /// Printed on the form, kept.
    Kept,
    Word,
    Amount,
    Date,
    Year,
    Number,
    Contact,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Piece {
    pub kind: Part,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TwinCell {
    pub x0: f32,
    pub x1: f32,
    pub pieces: Vec<Piece>,
}

impl TwinCell {
    pub fn text(&self) -> String {
        self.pieces.iter().map(|p| p.text.as_str()).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TwinLine {
    pub top: f32,
    pub bottom: f32,
    pub cells: Vec<TwinCell>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TwinPage {
    pub width: f32,
    pub height: f32,
    pub lines: Vec<TwinLine>,
}

/// One row of a statement, with the values made for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TwinRow {
    /// Page and line it is on, both from 1.
    pub page: usize,
    pub line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debit: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credit: Option<Decimal>,
    pub balance: Decimal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Twin {
    pub format: String,
    /// Always true: no value in it is anyone's.
    pub made_up: bool,
    pub document_type: String,
    pub country: Option<String>,
    pub pages: Vec<TwinPage>,
    /// The right answers for a statement's rows; empty when they were not read or don't add up.
    pub rows: Vec<TwinRow>,
}

// ---------------------------------------------------------------------------------------------
// Known phrases

fn tokens(text: &str) -> Vec<(usize, usize, String)> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{M}\p{N}*]+").unwrap());
    WORD.find_iter(text)
        .map(|m| (m.start(), m.end(), m.as_str().to_lowercase()))
        .collect()
}

/// Printed beside amounts; neither kept phrases nor anyone's details.
const CURRENCY: [&str; 4] = ["rs", "inr", "usd", "cad"];
/// Payment codes and small words that say nothing about anyone.
const HARMLESS: [&str; 32] = [
    "upi", "neft", "imps", "rtgs", "atm", "ach", "pos", "emi", "chq", "dr", "cr", "tds", "gst",
    "sip", "no", "of", "to", "for", "the", "and", "or", "in", "on", "at", "by", "is", "a", "an",
    "this", "not", "with", "from",
];

/// The phrases kept in a twin.
pub struct Phrases {
    known: HashSet<Vec<String>>,
    words: HashSet<String>,
    longest: usize,
}

impl Phrases {
    /// The built-in list, and what the packs say their forms print.
    pub fn new(packs: &Packs) -> Self {
        let mut all: Vec<String> = include_str!("twin_phrases.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(str::to_owned)
            .collect();
        for t in packs.all().iter().flat_map(|p| &p.types) {
            all.push(t.label.clone());
            all.extend(t.titles.iter().cloned());
            all.extend(t.hints.iter().cloned());
            all.extend(t.fields.iter().map(|f| f.label.clone()));
            for l in &t.read.lists {
                all.extend(l.columns.iter().map(|c| c.label.clone()));
            }
        }
        static BOX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*\(box[^)]*\)").unwrap());
        let known: HashSet<Vec<String>> = all
            .iter()
            .map(|p| tokens(&BOX.replace_all(p, "")))
            .map(|t| t.into_iter().map(|x| x.2).collect::<Vec<_>>())
            .filter(|t| !t.is_empty())
            .collect();
        Self {
            longest: known.iter().map(Vec::len).max().unwrap_or(1),
            words: known.iter().flatten().cloned().collect(),
            known,
        }
    }

    /// The byte ranges of `text` to keep; `taken` ranges (dates) are not looked at.
    fn kept(&self, text: &str, taken: &[(usize, usize)]) -> Vec<(usize, usize)> {
        static PAGE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)\bpage \d{1,3}( of \d{1,3})?\b").unwrap());
        let mut out: Vec<(usize, usize)> =
            PAGE.find_iter(text).map(|m| (m.start(), m.end())).collect();
        let toks: Vec<_> = tokens(text)
            .into_iter()
            .filter(|t| !taken.iter().any(|r| t.0 < r.1 && r.0 < t.1))
            .collect();
        // Segments: what stands between colons and bars.
        let mut segments: Vec<Vec<&(usize, usize, String)>> = vec![Vec::new()];
        let mut last = 0;
        for t in &toks {
            if text[last..t.0].contains([':', '|']) {
                segments.push(Vec::new());
            }
            last = t.1;
            segments.last_mut().expect("one").push(t);
        }
        for seg in segments {
            let is_box = |t: &str| {
                t.len() <= 3
                    && t.starts_with(|c: char| c.is_ascii_digit())
                    && t.chars().filter(char::is_ascii_digit).count() <= 2
            };
            let bare: Vec<_> = seg
                .iter()
                .filter(|t| !CURRENCY.contains(&t.2.as_str()))
                .collect();
            let mut i = 0;
            let mut found = false;
            while i < seg.len() {
                let most = self.longest.min(seg.len() - i);
                let n = (2..=most).rev().find(|n| {
                    let p: Vec<String> = seg[i..i + n].iter().map(|t| t.2.clone()).collect();
                    self.known.contains(&p)
                });
                let Some(n) = n else {
                    i += 1;
                    continue;
                };
                out.push((seg[i].0, seg[i + n - 1].1));
                // The box number a form prints before its label ("2 Federal income tax…").
                if i == 1 && is_box(&seg[0].2) {
                    out.push((seg[0].0, seg[0].1));
                }
                found = true;
                i += n;
            }
            let alone = match bare.as_slice() {
                [t] => Some(t),
                [b, t] if is_box(&b.2) => {
                    if self.known.contains(std::slice::from_ref(&t.2)) {
                        out.push((b.0, b.1));
                    }
                    Some(t)
                }
                _ => None,
            };
            if let Some(t) = alone.filter(|_| !found) {
                if self.known.contains(std::slice::from_ref(&t.2)) {
                    out.push((t.0, t.1));
                }
            }
        }
        for t in &toks {
            if CURRENCY.contains(&t.2.as_str()) || HARMLESS.contains(&t.2.as_str()) {
                out.push((t.0, t.1));
            }
        }
        out.sort_unstable();
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Dates and numbers

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const MON: &str = r"(jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sept?(?:ember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)";

#[derive(Clone, Copy)]
enum Shape {
    Iso,
    Numeric,
    DayMonth,
    MonthDay,
    MonthYear,
    DayOnly,
}

static DATES: LazyLock<Vec<(Shape, Regex)>> = LazyLock::new(|| {
    let re = |s: &str| Regex::new(&format!("(?i){}", s.replace("MON", MON))).unwrap();
    vec![
        (Shape::Iso, re(r"\b(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})\b")),
        (
            Shape::Numeric,
            re(r"\b(\d{1,2})[-/.](\d{1,2})[-/.](\d{4}|\d{2})\b"),
        ),
        (
            Shape::DayMonth,
            re(r"\b(\d{1,2})(?:st|nd|rd|th)?[ \-/.]*MON[ ,\-/.]+(\d{4}|\d{2})\b"),
        ),
        (
            Shape::MonthDay,
            re(r"\bMON[ .\-]+(\d{1,2})(?:st|nd|rd|th)?[ ,\-]+(\d{4}|\d{2})\b"),
        ),
        (Shape::MonthYear, re(r"\bMON[ ,.\-]+(\d{4})\b")),
        (Shape::DayOnly, re(r"\bMON[ .\-]+(\d{1,2})\b")),
    ]
});

/// A date as printed: year (0: not printed), month, day (0: not printed), and where each is.
#[derive(Clone)]
struct Printed {
    at: (usize, usize),
    ymd: (i32, u32, u32),
    year: Option<(usize, usize)>,
    month: (usize, usize),
    day: Option<(usize, usize)>,
}

fn dates_in(text: &str, order: DateOrder) -> Vec<Printed> {
    let mut out: Vec<Printed> = Vec::new();
    for (shape, re) in DATES.iter() {
        for c in re.captures_iter(text) {
            let whole = c.get(0).expect("whole");
            if out
                .iter()
                .any(|d| whole.start() < d.at.1 && d.at.0 < whole.end())
            {
                continue;
            }
            let g = |i: usize| c.get(i).expect("group");
            let (y, m, d) = match shape {
                Shape::Iso => (Some(g(1)), g(2), Some(g(3))),
                Shape::Numeric => {
                    let n = |i: usize| g(i).as_str().parse::<u32>().unwrap_or(0);
                    let month_first = n(2) > 12 || (order == DateOrder::MonthFirst && n(1) <= 12);
                    if month_first {
                        (Some(g(3)), g(1), Some(g(2)))
                    } else {
                        (Some(g(3)), g(2), Some(g(1)))
                    }
                }
                Shape::DayMonth => (Some(g(3)), g(2), Some(g(1))),
                Shape::MonthDay => (Some(g(3)), g(1), Some(g(2))),
                Shape::MonthYear => (Some(g(2)), g(1), None),
                Shape::DayOnly => (None, g(1), Some(g(2))),
            };
            let month = m.as_str().parse::<u32>().unwrap_or_else(|_| {
                let p = m.as_str()[..3].to_lowercase();
                MONTHS
                    .iter()
                    .position(|x| x.to_lowercase().starts_with(&p))
                    .map_or(0, |i| i as u32 + 1)
            });
            let year = y.map_or(0, |y| {
                let n: i32 = y.as_str().parse().unwrap_or(0);
                match n {
                    100.. => n,
                    70..=99 => 1900 + n,
                    _ => 2000 + n,
                }
            });
            let day = d.map_or(0, |d| d.as_str().parse().unwrap_or(0));
            let real =
                NaiveDate::from_ymd_opt(if year == 0 { 2024 } else { year }, month, day.max(1));
            if real.is_none()
                || (d.is_some() && day == 0)
                || !(year == 0 || (1900..2100).contains(&year))
            {
                continue;
            }
            let r = |m: regex::Match| (m.start(), m.end());
            out.push(Printed {
                at: r(whole),
                ymd: (year, month, day),
                year: y.map(r),
                month: r(m),
                day: d.map(r),
            });
        }
    }
    out.sort_by_key(|d| d.at.0);
    out
}

fn last_day(y: i32, m: u32) -> u32 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map_or(28, |d| d.day())
}

/// Random numbers, from the system's.
struct Rng(u64);

impl Rng {
    fn new() -> Result<Self, TwinError> {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).map_err(|e| TwinError::Random(e.to_string()))?;
        Ok(Self(u64::from_le_bytes(b)))
    }

    fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn between(&mut self, a: u32, b: u32) -> u32 {
        a + self.below(u64::from(b.saturating_sub(a)) + 1) as u32
    }
}

/// Everyday words that are nobody's name.
const POOL: [&str; 72] = [
    "ink",
    "oak",
    "tin",
    "jar",
    "map",
    "cup",
    "fig",
    "bay",
    "kite",
    "lamp",
    "leaf",
    "moss",
    "sand",
    "bolt",
    "corn",
    "drum",
    "gate",
    "wool",
    "amber",
    "brick",
    "cedar",
    "cloud",
    "ferry",
    "grain",
    "honey",
    "maple",
    "ocean",
    "pearl",
    "river",
    "stone",
    "anchor",
    "basket",
    "candle",
    "copper",
    "garden",
    "harbor",
    "island",
    "kettle",
    "lantern",
    "meadow",
    "marble",
    "orchard",
    "pebble",
    "ribbon",
    "saddle",
    "timber",
    "valley",
    "window",
    "blanket",
    "compass",
    "feather",
    "granite",
    "library",
    "mineral",
    "pottery",
    "quarter",
    "station",
    "thimble",
    "mountain",
    "notebook",
    "sailboat",
    "umbrella",
    "windmill",
    "carpentry",
    "lighthouse",
    "pineapple",
    "snowflake",
    "strawberry",
    "watermelon",
    "marketplace",
    "wheelbarrow",
    "thunderstorm",
];

struct Maker<'a> {
    phrases: &'a Phrases,
    rng: Rng,
    order: DateOrder,
    years_back: i32,
    days: HashMap<(i32, u32, u32), (i32, u32, u32)>,
    words: HashMap<String, String>,
    ids: HashMap<String, String>,
    amounts: HashMap<Decimal, Decimal>,
    /// Amounts decided by where they are: a statement's rows.
    placed: HashMap<(usize, usize, Decimal), Decimal>,
    indian: bool,
    /// What was replaced, to check that none of it comes back.
    gone: HashSet<String>,
}

impl Maker<'_> {
    /// Decide what each date becomes: years go back together, the first and last day of a month
    /// stay (they are the statement's period), and the days between are drawn again in order.
    fn plan_dates(&mut self, pages: &[PageText]) {
        let mut seen: BTreeSet<(i32, u32, u32)> = BTreeSet::new();
        for l in pages.iter().flat_map(|p| &p.lines) {
            for c in &l.cells {
                seen.extend(dates_in(&c.text, self.order).into_iter().map(|d| d.ymd));
            }
        }
        let newest = seen.iter().map(|d| d.0).max().unwrap_or(0);
        let mut months: BTreeMap<(i32, u32), Vec<u32>> = BTreeMap::new();
        for &(y, m, d) in &seen {
            if y != 0 && y < newest - 10 {
                // A birth date, or another date about the person: nothing of it stays.
                let ny = y - self.years_back - self.rng.between(0, 6) as i32;
                // Never the month it was, so never the birthday either.
                let nm = (m - 1 + self.rng.between(1, 11)) % 12 + 1;
                let nd = if d == 0 { 0 } else { self.rng.between(1, 28) };
                self.days.insert((y, m, d), (ny, nm, nd));
            } else {
                months.entry((y, m)).or_default().push(d);
            }
        }
        for ((y, m), days) in months {
            let ny = if y == 0 { 0 } else { y - self.years_back };
            let real = |y: i32| if y == 0 { 2023 } else { y };
            let (old_last, new_last) = (last_day(real(y), m), last_day(real(ny), m));
            let inner: Vec<u32> = days
                .iter()
                .copied()
                .filter(|&d| d > 1 && d < old_last)
                .collect();
            let mut free: Vec<u32> = (2..new_last).collect();
            while free.len() > inner.len() {
                let i = self.rng.below(free.len() as u64) as usize;
                free.remove(i);
            }
            for d in days {
                let nd = match d {
                    0 | 1 => d,
                    _ if d >= old_last => new_last,
                    _ => {
                        let i = inner.iter().position(|&x| x == d).unwrap_or(0);
                        free.get(i).copied().unwrap_or(new_last - 1)
                    }
                };
                self.days.insert((y, m, d), (ny, m, nd));
            }
        }
    }

    /// Make a statement's amounts so that they still add up, when the originals do.
    fn plan_rows(&mut self, r: &Reading) -> Vec<TwinRow> {
        struct Old {
            page: usize,
            line: usize,
            debit: Option<Decimal>,
            credit: Option<Decimal>,
            balance: Decimal,
        }
        let mut old: Vec<Old> = Vec::new();
        for t in &r.transactions {
            let Some(b) = &t.balance else {
                return Vec::new();
            };
            old.push(Old {
                page: t.at.page as usize,
                line: t.at.line + 1,
                debit: t.debit.as_ref().map(|x| x.value),
                credit: t.credit.as_ref().map(|x| x.value),
                balance: b.value,
            });
        }
        let zero = Decimal::ZERO;
        let effect = |o: &Old| o.credit.unwrap_or(zero) - o.debit.unwrap_or(zero);
        let Some(first) = old.first() else {
            return Vec::new();
        };
        let opening = first.balance - effect(first);
        let mut run = opening;
        for o in &old {
            run += effect(o);
            if run != o.balance || o.balance < zero {
                return Vec::new();
            }
        }
        let made: Vec<(Option<Decimal>, Option<Decimal>)> = old
            .iter()
            .map(|o| {
                (
                    o.debit.map(|v| self.like(v)),
                    o.credit.map(|v| self.like(v)),
                )
            })
            .collect();
        let step =
            |m: &(Option<Decimal>, Option<Decimal>)| m.1.unwrap_or(zero) - m.0.unwrap_or(zero);
        let mut start = self.like(opening);
        let (mut run, mut low) = (start, start);
        for m in &made {
            run += step(m);
            low = low.min(run);
        }
        if low < zero {
            start += -low + self.like(Decimal::new(99_999, 2));
        }
        let mut rows = Vec::new();
        let (mut run, mut out, mut into) = (start, zero, zero);
        self.amounts.insert(opening, start);
        for (o, m) in old.iter().zip(&made) {
            run += step(m);
            out += m.0.unwrap_or(zero);
            into += m.1.unwrap_or(zero);
            for (was, now) in [
                (o.debit, m.0),
                (o.credit, m.1),
                (Some(o.balance), Some(run)),
            ] {
                if let (Some(was), Some(now)) = (was, now) {
                    self.placed.insert((o.page, o.line, was), now);
                    self.amounts.entry(was).or_insert(now);
                }
            }
            rows.push(TwinRow {
                page: o.page,
                line: o.line,
                debit: m.0,
                credit: m.1,
                balance: run,
            });
        }
        let sum = |f: fn(&Old) -> Option<Decimal>| old.iter().filter_map(f).sum::<Decimal>();
        for (field, was, now) in [
            ("opening_balance", opening, start),
            ("closing_balance", old[old.len() - 1].balance, run),
            ("total_debits", sum(|o| o.debit), out),
            ("total_credits", sum(|o| o.credit), into),
        ] {
            for f in r.facts.iter().filter(|f| f.field == field) {
                if f.value == Some(was) {
                    self.placed
                        .insert((f.at.page as usize, f.at.line + 1, was), now);
                }
            }
        }
        rows
    }

    /// A made-up amount with as many digits before the point.
    fn like(&mut self, v: Decimal) -> Decimal {
        if v.is_zero() {
            return v;
        }
        let whole = v.abs().trunc().to_string();
        let mut s = String::new();
        for i in 0..whole.len() {
            let d = if i == 0 && whole != "0" {
                self.rng.between(1, 9)
            } else if whole == "0" {
                0
            } else {
                self.rng.between(0, 9)
            };
            s.push_str(&d.to_string());
        }
        // Whole amounts stay whole: tax forms print them so.
        let cents = if v.fract().is_zero() {
            0
        } else {
            self.rng.between(1, 99)
        };
        format!("{s}.{cents:02}").parse().unwrap_or(v)
    }

    fn amount(&mut self, printed: &str, page: usize, line: usize) -> String {
        let Ok(was) = printed.replace(',', "").parse::<Decimal>() else {
            return self.id(printed);
        };
        let now = match self.placed.get(&(page, line, was)) {
            Some(n) => *n,
            None => match self.amounts.get(&was) {
                Some(n) => *n,
                None => {
                    let mut n = self.like(was);
                    for _ in 0..8 {
                        if n != was || was.is_zero() {
                            break;
                        }
                        n = self.like(was);
                    }
                    self.amounts.insert(was, n);
                    n
                }
            },
        };
        let digits: String = printed.chars().filter(char::is_ascii_digit).collect();
        if digits.len() >= 4 && !was.is_zero() {
            self.gone.insert(digits);
        }
        let places = printed.split_once('.').map_or(0, |(_, f)| f.len());
        let fixed = format!("{:.*}", places, now.round_dp(places as u32));
        let (whole, rest) = match fixed.split_once('.') {
            Some((w, f)) => (w.to_owned(), format!(".{f}")),
            None => (fixed, String::new()),
        };
        let grouped = printed.contains(',') || whole.len() > printed.len().min(4);
        if !grouped || whole.len() <= 3 {
            return format!("{whole}{rest}");
        }
        let (mut head, tail) = whole.split_at(whole.len() - 3);
        let mut groups = vec![tail.to_owned()];
        let size = if self.indian { 2 } else { 3 };
        while !head.is_empty() {
            let (h, t) = head.split_at(head.len().saturating_sub(size));
            groups.push(t.to_owned());
            head = h;
        }
        groups.reverse();
        format!("{}{rest}", groups.join(","))
    }

    fn id(&mut self, printed: &str) -> String {
        if let Some(x) = self.ids.get(printed) {
            return x.clone();
        }
        // A run of X or * is a mask, not a value.
        let masked = printed
            .chars()
            .filter(|c| matches!(c, 'X' | 'x' | '*'))
            .count()
            >= 3;
        let new: String = printed
            .chars()
            .map(|c| match c {
                '0'..='9' => char::from(b'0' + self.rng.below(10) as u8),
                'X' | 'x' | '*' if masked => c,
                c if c.is_uppercase() => char::from(b'A' + self.rng.below(26) as u8),
                c if c.is_alphabetic() => char::from(b'a' + self.rng.below(26) as u8),
                c if c.is_numeric() => char::from(b'0' + self.rng.below(10) as u8),
                c => c,
            })
            .collect();
        if printed.chars().count() >= 4 {
            self.gone.insert(printed.to_lowercase());
        }
        self.ids.insert(printed.to_owned(), new.clone());
        new
    }

    fn word(&mut self, printed: &str) -> String {
        let key = printed.to_lowercase();
        let n = key.chars().count();
        if n <= 2 {
            return self.id(printed);
        }
        if n >= 4 && !self.phrases.words.contains(&key) {
            self.gone.insert(key.clone());
        }
        let new = match self.words.get(&key) {
            Some(w) => w.clone(),
            None => {
                let near: Vec<&str> = (1..)
                    .map(|by| {
                        POOL.iter()
                            .copied()
                            .filter(|w| w.len().abs_diff(n) <= by && **w != key)
                            .collect::<Vec<_>>()
                    })
                    .find(|v| v.len() >= 6)
                    .unwrap_or_default();
                let w = near[self.rng.below(near.len() as u64) as usize].to_owned();
                self.words.insert(key, w.clone());
                w
            }
        };
        let first_upper = printed.chars().next().is_some_and(char::is_uppercase);
        if first_upper && printed.chars().all(|c| !c.is_lowercase()) {
            new.to_uppercase()
        } else if first_upper {
            new[..1].to_uppercase() + &new[1..]
        } else {
            new
        }
    }

    fn date(&mut self, text: &str, d: &Printed) -> String {
        let (y, m, day) = self.days.get(&d.ymd).copied().unwrap_or(d.ymd);
        let mut edits: Vec<((usize, usize), String)> = Vec::new();
        if let Some(r) = d.year {
            edits.push((
                r,
                if r.1 - r.0 == 2 {
                    format!("{:02}", y.rem_euclid(100))
                } else {
                    y.to_string()
                },
            ));
        }
        let number = |r: (usize, usize), n: u32| {
            if r.1 - r.0 == 2 {
                format!("{n:02}")
            } else {
                n.to_string()
            }
        };
        let was = &text[d.month.0..d.month.1];
        edits.push((
            d.month,
            if was.starts_with(|c: char| c.is_ascii_digit()) {
                number(d.month, m)
            } else {
                let name = MONTHS[m as usize - 1];
                let name = if was.len() > 4 || (was.len() == 4 && name.len() == 4) {
                    name
                } else {
                    &name[..3]
                };
                if was.chars().all(char::is_uppercase) {
                    name.to_uppercase()
                } else {
                    name.to_owned()
                }
            },
        ));
        if let Some(r) = d.day {
            edits.push((r, number(r, day)));
        }
        edits.sort_by_key(|e| e.0);
        let (mut out, mut at) = (String::new(), d.at.0);
        for ((a, b), s) in edits {
            out.push_str(&text[at..a]);
            out.push_str(&s);
            at = b;
        }
        out + &text[at..d.at.1]
    }

    fn cell(&mut self, text: &str, page: usize, line: usize) -> Vec<Piece> {
        static LOOSE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?x)
                (?P<contact>[^\s:|]*@[^\s|]*|(?i:https?://|www\.)\S+|\b[\w-]+(?:\.[\w-]+)*\.(?i:com|org|net|gov|edu|in|ca|co)\b\S*)
                |(?P<amount>\b\d[\d,]*\.\d{1,2}\b|\b\d{1,3}(?:,\d{2,3})+\b)
                |(?P<years>\b(?:19|20)\d{2}\s?[-/–]\s?(?:(?:19|20)\d{2}|\d{2})\b)
                |(?P<year>\b(?:19|20)\d{2}\b)
                |(?P<id>[\p{L}\p{M}*]*\p{N}[\p{L}\p{M}\p{N}*]*|[Xx*]{3,})
                |(?P<word>[\p{L}\p{M}]+)",
            )
            .unwrap()
        });
        let dates = dates_in(text, self.order);
        let taken: Vec<(usize, usize)> = dates.iter().map(|d| d.at).collect();
        let kept = self.phrases.kept(text, &taken);
        let mut done: Vec<(usize, usize, Piece)> = Vec::new();
        for d in &dates {
            let text = self.date(text, d);
            let kind = Part::Date;
            done.push((d.at.0, d.at.1, Piece { kind, text }));
        }
        for m in LOOSE.captures_iter(text) {
            let whole = m.get(0).expect("whole");
            let (a, b) = (whole.start(), whole.end());
            let hits = |r: &(usize, usize)| a < r.1 && r.0 < b;
            let contact = m.name("contact").is_some();
            if taken.iter().any(hits) || (!contact && kept.iter().any(hits)) {
                continue;
            }
            let s = whole.as_str();
            let back = |y: &str| (y.parse::<i32>().unwrap_or(2000) - self.years_back).to_string();
            let (kind, text) = if contact {
                self.gone.insert(s.to_lowercase());
                let made = if s.contains('@') {
                    "name@example.com"
                } else {
                    "www.example.com"
                };
                (Part::Contact, made.to_owned())
            } else if m.name("amount").is_some() {
                (Part::Amount, self.amount(s, page, line))
            } else if m.name("years").is_some() {
                let first: i32 = s[..4].parse().unwrap_or(2000);
                let end = s
                    .rfind(|c: char| !c.is_ascii_digit())
                    .map_or(4, |i| i + s[i..].chars().next().map_or(1, char::len_utf8));
                let short = s.len() - end == 2;
                let second: i32 =
                    s[end..].parse().unwrap_or(0) + if short { first / 100 * 100 } else { 0 };
                let second = second - self.years_back;
                let second = if short {
                    format!("{:02}", second.rem_euclid(100))
                } else {
                    second.to_string()
                };
                let first = first - self.years_back;
                (Part::Year, format!("{first}{}{second}", &s[4..end]))
            } else if m.name("year").is_some() {
                (Part::Year, back(s))
            } else if m.name("id").is_some() {
                (Part::Number, self.id(s))
            } else {
                (Part::Word, self.word(s))
            };
            done.push((a, b, Piece { kind, text }));
        }
        done.sort_by_key(|d| d.0);
        let mut out: Vec<Piece> = Vec::new();
        let mut at = 0;
        let keep = |out: &mut Vec<Piece>, s: &str| {
            if !s.is_empty() {
                out.push(Piece {
                    kind: Part::Kept,
                    text: s.to_owned(),
                });
            }
        };
        for (a, b, p) in done {
            if a < at {
                continue;
            }
            keep(&mut out, &text[at..a]);
            out.push(p);
            at = b;
        }
        keep(&mut out, &text[at..]);
        out
    }
}

fn identity(pages: &[PageText]) -> bool {
    static MRZ: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[PVIAC][A-Z<][A-Z<]{3}[A-Z<]*<<").unwrap());
    let words = [
        "passport",
        "aadhaar",
        "driving licence",
        "driver's license",
        "driver license",
        "driver's licence",
        "identity card",
        "resident card",
        "residence permit",
        "birth certificate",
        "visa grant",
        "social security card",
    ];
    pages.iter().any(|p| {
        let top: String = p
            .lines
            .iter()
            .filter(|l| l.top < p.height / 3.0)
            .map(|l| l.text().to_lowercase() + "\n")
            .collect();
        MRZ.is_match(&p.text().replace(' ', "")) || words.iter().any(|w| top.contains(w))
    })
}

/// Make the twin of a document from its text and what the rules read in it. The pages used are
/// the first [`MAX_PAGES`] of `pages`.
pub fn make(
    pages: &[PageText],
    packs: &Packs,
    known: &crate::read::Knowledge,
) -> Result<Twin, TwinError> {
    let pages = &pages[..pages.len().min(MAX_PAGES)];
    if identity(pages) {
        return Err(TwinError::Identity);
    }
    if let Some(p) = pages.iter().find(|p| p.lines.is_empty()) {
        return Err(TwinError::NoText(p.page));
    }
    let r = crate::read::read(pages, known);
    let phrases = Phrases::new(packs);
    for _ in 0..20 {
        let (twin, gone) = attempt(pages, &r, &phrases)?;
        if !comes_back(&twin, &gone) {
            return Ok(twin);
        }
    }
    Err(TwinError::Leak)
}

fn attempt(
    pages: &[PageText],
    r: &Reading,
    phrases: &Phrases,
) -> Result<(Twin, HashSet<String>), TwinError> {
    static LAKH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d,\d{2},\d{3}").unwrap());
    let mut rng = Rng::new()?;
    let years_back = rng.between(1, 8) as i32;
    let mut m = Maker {
        phrases,
        rng,
        order: crate::read::date_order_of(pages, r.jurisdiction),
        years_back,
        days: HashMap::new(),
        words: HashMap::new(),
        ids: HashMap::new(),
        amounts: HashMap::new(),
        placed: HashMap::new(),
        indian: r.jurisdiction == Some(Jurisdiction::India)
            || pages.iter().any(|p| LAKH.is_match(&p.text())),
        gone: HashSet::new(),
    };
    m.plan_dates(pages);
    let rows = m.plan_rows(r);
    let round = |v: f32| (v * 10.0).round() / 10.0;
    let mut out = Vec::new();
    for (pi, p) in pages.iter().enumerate() {
        let mut lines = Vec::new();
        for (li, l) in p.lines.iter().enumerate() {
            let mut cells = Vec::new();
            for c in &l.cells {
                let pieces = m.cell(&c.text, pi + 1, li + 1);
                let (mut x0, mut x1) = (c.x0, c.x1);
                if pieces.iter().any(|p| p.kind != Part::Kept) {
                    // The width of a made-up text, not of what it replaced.
                    let each = (l.bottom - l.top).max(4.0) * 0.5;
                    let chars: usize = pieces.iter().map(|p| p.text.chars().count()).sum();
                    let wide = each * chars as f32;
                    if pieces
                        .iter()
                        .all(|p| p.kind == Part::Amount || p.text.trim().len() <= 2)
                    {
                        x0 = (x1 - wide).max(0.0);
                    } else {
                        x1 = x0 + wide;
                    }
                }
                cells.push(TwinCell {
                    x0: round(x0),
                    x1: round(x1),
                    pieces,
                });
            }
            // A made-up text may be longer than what it replaced: never over its neighbour.
            for i in 1..cells.len() {
                let next: f32 = cells[i].x0;
                let c: &mut TwinCell = &mut cells[i - 1];
                if c.x1 > next - 3.0 && next - 3.0 > c.x0 {
                    c.x1 = round(next - 3.0);
                }
            }
            lines.push(TwinLine {
                top: round(l.top),
                bottom: round(l.bottom),
                cells,
            });
        }
        out.push(TwinPage {
            width: round(p.width),
            height: round(p.height),
            lines,
        });
    }
    let twin = Twin {
        format: FORMAT.to_owned(),
        made_up: true,
        document_type: r.doc_type.as_str().to_owned(),
        country: r.jurisdiction.map(|j| j.as_str().to_owned()),
        pages: out,
        rows,
    };
    Ok((twin, m.gone))
}

/// Whether anything that was replaced is in the twin after all.
fn comes_back(t: &Twin, gone: &HashSet<String>) -> bool {
    t.pages
        .iter()
        .flat_map(|p| &p.lines)
        .flat_map(|l| &l.cells)
        .any(|c| {
            c.pieces.iter().any(|p| {
                let digits: String = p.text.chars().filter(char::is_ascii_digit).collect();
                (p.kind == Part::Amount && gone.contains(&digits))
                    || gone.contains(&p.text.to_lowercase())
                    || tokens(&p.text).iter().any(|t| gone.contains(&t.2))
            })
        })
}

/// What is wrong with a twin someone offers, judged without its original: kept words that no
/// form is known to print, made-up words that this program does not make, and anything that is
/// not in the format. Empty when it looks as if [`make`] made it. Numbers can't be judged.
pub fn check(json: &str, packs: &Packs) -> Vec<String> {
    let t: Twin = match serde_json::from_str(json) {
        Ok(t) => t,
        Err(e) => return vec![format!("not a layout twin: {e}")],
    };
    let mut out = Vec::new();
    if t.format != FORMAT || !t.made_up {
        out.push(format!("not {FORMAT}, or not marked as made up"));
    }
    let plain = |s: &str| {
        s.len() <= 40
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    if !plain(&t.document_type) {
        out.push("document_type is not a type id".to_owned());
    }
    if t.country
        .as_ref()
        .is_some_and(|c| Jurisdiction::from_id(c).is_none())
    {
        out.push("country is not one the packs know".to_owned());
    }
    if t.pages.len() > MAX_PAGES {
        out.push(format!("more than {MAX_PAGES} pages"));
    }
    let phrases = Phrases::new(packs);
    for (pi, p) in t.pages.iter().enumerate() {
        for (li, l) in p.lines.iter().enumerate() {
            let at = format!("page {}, line {}", pi + 1, li + 1);
            for c in &l.cells {
                let text = c.text();
                // Dates are looked at with their pieces, as when the twin was made.
                let (mut spans, mut taken, mut i) = (Vec::new(), Vec::new(), 0);
                for piece in &c.pieces {
                    let end = i + piece.text.len();
                    if piece.kind == Part::Kept {
                        spans.push((i, end));
                    } else {
                        taken.push((i, end));
                    }
                    i = end;
                }
                let kept = phrases.kept(&text, &taken);
                for (a, b, w) in tokens(&text) {
                    if spans.iter().any(|s| s.0 <= a && b <= s.1)
                        && !kept.iter().any(|k| k.0 <= a && b <= k.1)
                    {
                        out.push(format!("{at}: \u{201c}{w}\u{201d} is marked as kept, but no form is known to print it there"));
                    }
                }
                for piece in &c.pieces {
                    let s = piece.text.as_str();
                    let ok = match piece.kind {
                        Part::Kept => true,
                        Part::Word => s.chars().count() <= 2 || POOL.contains(&&*s.to_lowercase()),
                        Part::Contact => ["name@example.com", "www.example.com"].contains(&s),
                        Part::Amount => s.chars().all(|c| c.is_ascii_digit() || ",.".contains(c)),
                        Part::Year => s.chars().all(|c| c.is_ascii_digit() || " -/–".contains(c)),
                        Part::Number => tokens(s).len() <= 1 && s.chars().count() <= 40,
                        Part::Date => dates_in(s, DateOrder::Unknown)
                            .first()
                            .is_some_and(|d| d.at == (0, s.len())),
                    };
                    if !ok {
                        out.push(format!(
                            "{at}: \u{201c}{s}\u{201d} is not something this program makes up"
                        ));
                    }
                }
            }
        }
    }
    out
}

/// A page to look at: the original (`images`, PNG, one a page) beside its twin, with every word
/// kept from the original in black and every made-up one in green. It holds the original: keep
/// it on this computer and delete it after.
pub fn preview(t: &Twin, images: &[Vec<u8>]) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut body = String::new();
    for (p, png) in t.pages.iter().zip(images) {
        let mut text = String::new();
        for l in &p.lines {
            let size = ((l.bottom - l.top) * 0.95).clamp(5.0, 24.0);
            for c in &l.cells {
                let spans: String = c
                    .pieces
                    .iter()
                    .map(|p| {
                        let class = if p.kind == Part::Kept { "k" } else { "m" };
                        format!("<tspan class=\"{class}\">{}</tspan>", esc(&p.text))
                    })
                    .collect();
                text.push_str(&format!(
                    "<text x=\"{}\" y=\"{}\" font-size=\"{size:.1}\" textLength=\"{:.1}\" lengthAdjust=\"spacingAndGlyphs\" xml:space=\"preserve\">{spans}</text>",
                    c.x0,
                    l.bottom,
                    (c.x1 - c.x0).max(1.0)
                ));
            }
        }
        body.push_str(&format!(
            "<section><figure><figcaption>Your document. Stays on this computer</figcaption><img alt=\"\" src=\"data:image/png;base64,{}\"></figure><figure><figcaption>The twin. This is what you would share</figcaption><svg viewBox=\"0 0 {} {}\">{text}</svg></figure></section>",
            base64::engine::general_purpose::STANDARD.encode(png),
            p.width,
            p.height
        ));
    }
    format!(
        "<!DOCTYPE html><html lang=\"en\"><meta charset=\"utf-8\"><title>Check the twin</title><style>\
        body{{font:15px/1.5 -apple-system,sans-serif;margin:24px;background:#eee;color:#111}}\
        h1{{font-size:20px;margin:0}}p{{margin:4px 0 20px;max-width:70ch}}\
        section{{display:grid;grid-template-columns:1fr 1fr;gap:20px;margin-bottom:24px}}\
        figure{{margin:0}}figcaption{{font-weight:600;margin-bottom:6px}}\
        img,svg{{width:100%;background:#fff;display:block;box-shadow:0 1px 4px #0003}}\
        svg{{font-family:Helvetica,Arial,sans-serif}}.k{{fill:#111}}.m{{fill:#0a7d33}}\
        b.k{{color:#111}}b.m{{color:#0a7d33}}</style>\
        <h1>Is anything real left?</h1>\
        <p><b class=\"k\">Black</b> was kept from your document. <b class=\"m\">Green</b> is made up. \
        Read the black words: a name, an address or a number of yours there means don't share it.</p>{body}</html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn sample(file: &str) -> Vec<PageText> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../samples")
            .join(file);
        crate::pdf::Pdf::get()
            .unwrap()
            .text_pages(&std::fs::read(p).unwrap())
            .unwrap()
    }

    fn packs() -> Packs {
        Packs::load(&[Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs")]).0
    }

    fn text(t: &Twin) -> String {
        let cells = t.pages.iter().flat_map(|p| &p.lines).flat_map(|l| &l.cells);
        cells.map(|c| c.text() + "\n").collect()
    }

    /// Whether `s` holds `what`: a number as a whole, not by chance inside a made-up one.
    fn holds(s: &str, what: &str) -> bool {
        if what.chars().all(|c| c.is_ascii_digit()) {
            tokens(s).iter().any(|t| t.2 == what)
        } else {
            s.contains(what)
        }
    }

    fn one_line(cells: &[&str]) -> Vec<PageText> {
        let cells = cells
            .iter()
            .enumerate()
            .map(|(i, c)| crate::pdf::Cell {
                x0: 40.0 + 150.0 * i as f32,
                x1: 140.0 + 150.0 * i as f32,
                text: (*c).to_owned(),
            })
            .collect();
        vec![PageText {
            page: 1,
            width: 600.0,
            height: 800.0,
            lines: vec![crate::pdf::Line {
                top: 400.0,
                bottom: 410.0,
                cells,
            }],
        }]
    }

    fn twin_of(pages: &[PageText]) -> Twin {
        make(pages, &packs(), &Default::default()).unwrap()
    }

    #[test]
    fn a_statement_keeps_its_labels_and_none_of_its_values() {
        for _ in 0..20 {
            let t = twin_of(&sample("pdf/statement-open.pdf"));
            let s = text(&t);
            for kept in [
                "Statement of Account",
                "Account holder",
                "Closing Balance",
                "Debit",
            ] {
                assert!(s.contains(kept), "{kept} in {s}");
            }
            for gone in [
                "Aranya",
                "Asha",
                "Rao",
                "4321",
                "XXXXXXXX4321",
                "ARNY",
                "Sundar",
                "Employer",
                "85,000",
                "71,218",
                "2024",
                "Rent",
            ] {
                assert!(!holds(&s, gone), "{gone} in {s}");
            }
            assert_eq!(t.document_type, "bank-statement");
        }
    }

    #[test]
    fn made_up_amounts_still_add_up() {
        for file in [
            "pdf/statement-open.pdf",
            "pdf/statement-logo.pdf",
            "eval/eval-twopage.pdf",
        ] {
            let t = twin_of(&sample(file));
            assert!(t.rows.len() >= 4, "{file}: {} rows", t.rows.len());
            for w in t.rows.windows(2) {
                let step = w[1].credit.unwrap_or_default() - w[1].debit.unwrap_or_default();
                assert_eq!(w[0].balance + step, w[1].balance, "{file}");
            }
            // The rows say what the page says.
            for r in &t.rows {
                let line = &t.pages[r.page - 1].lines[r.line - 1];
                let printed: String = line
                    .cells
                    .iter()
                    .map(|c| c.text().replace(',', "") + " ")
                    .collect();
                assert!(
                    printed.contains(&format!("{:.2}", r.balance)),
                    "{file}: {printed}"
                );
            }
        }
    }

    #[test]
    fn the_twin_reads_as_the_same_kind_of_document() {
        let t = twin_of(&sample("pdf/statement-open.pdf"));
        let pages: Vec<PageText> = t
            .pages
            .iter()
            .enumerate()
            .map(|(i, p)| PageText {
                page: i as u32 + 1,
                width: p.width,
                height: p.height,
                lines: p
                    .lines
                    .iter()
                    .map(|l| crate::pdf::Line {
                        top: l.top,
                        bottom: l.bottom,
                        cells: l
                            .cells
                            .iter()
                            .map(|c| crate::pdf::Cell {
                                x0: c.x0,
                                x1: c.x1,
                                text: c.text(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect();
        let r = crate::read::read(&pages, &Default::default());
        assert_eq!(r.doc_type.as_str(), "bank-statement");
        assert_eq!(r.transactions.len(), t.rows.len());
        assert!(r.period.is_some());
    }

    #[test]
    fn form_words_that_are_also_names_are_not_kept_in_a_name() {
        let t = twin_of(&one_line(&[
            "Bill Grant",
            "Name: Price Rose",
            "Mark Page Amount",
        ]));
        let s = text(&t);
        for gone in ["Bill", "Grant", "Price", "Rose", "Mark", "Amount"] {
            assert!(!holds(&s, gone), "{gone} in {s}");
        }
        assert!(s.contains("Name:"));
    }

    #[test]
    fn contacts_ids_and_birth_dates_are_replaced() {
        for _ in 0..20 {
            let t = twin_of(&one_line(&[
                "someone.real@mail.example",
                "PAN: ABCDE1234F DOB 17/08/1984",
                "www.realsite.com 98765 43210 on 14/03/2025",
            ]));
            let s = text(&t);
            for gone in [
                "someone", "ABCDE", "1234F", "1984", "17/08", "realsite", "98765", "43210", "2025",
            ] {
                assert!(!holds(&s, gone), "{gone} in {s}");
            }
            assert!(s.contains("name@example.com") && s.contains("PAN:"));
        }
    }

    #[test]
    fn no_sample_gives_away_a_name_or_a_number() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples");
        let packs = packs();
        let mut seen = 0;
        for dir in ["pdf", "us", "ca", "eval"] {
            for e in std::fs::read_dir(root.join(dir)).unwrap().flatten() {
                let name = format!("{dir}/{}", e.file_name().to_string_lossy());
                if !name.ends_with(".pdf") || name.contains("locked") || name.contains("scan") {
                    continue;
                }
                let pages = sample(&name);
                let t = match make(&pages, &packs, &Default::default()) {
                    Ok(t) => t,
                    Err(e) => panic!("{name}: {e}"),
                };
                seen += 1;
                let json = serde_json::to_string(&t).unwrap();
                assert_eq!(check(&json, &packs), Vec::<String>::new(), "{name}");
                let s = text(&t);
                for l in pages.iter().flat_map(|p| &p.lines) {
                    for c in &l.cells {
                        // Every run of four or more digits, and every invented name.
                        for (_, _, w) in tokens(&c.text) {
                            let digits = w.len() >= 4 && w.chars().all(|c| c.is_ascii_digit());
                            let year = w.len() == 4 && (w.starts_with("19") || w.starts_with("20"));
                            if digits
                                && !year
                                && !["1098", "1099", "5498", "1040", "5008"].contains(&&*w)
                            {
                                assert!(!holds(&s, &w), "{name}: {w}");
                            }
                        }
                    }
                }
                for who in [
                    "Asha",
                    "Meera",
                    "Aranya",
                    "Northstar",
                    "Cedar Brokerage",
                    "Coral",
                    "Lakeview",
                    "Birch",
                    "Harbour",
                    "Birchwood",
                ] {
                    assert!(!s.contains(who), "{name}: {who} in {s}");
                }
                // Nothing drawn over its neighbour.
                for l in t.pages.iter().flat_map(|p| &p.lines) {
                    for w in l.cells.windows(2) {
                        assert!(
                            w[0].x1 <= w[1].x0 || w[0].x0 + 3.0 >= w[1].x0,
                            "{name}: overlap"
                        );
                    }
                }
            }
        }
        assert!(seen > 35, "{seen} samples");
    }

    #[test]
    fn a_twin_changed_by_hand_is_found_out() {
        let good = serde_json::to_string(&twin_of(&one_line(&[
            "Account holder: Someone Real",
            "PAN: ABCDE1234F",
        ])))
        .unwrap();
        let p = packs();
        assert!(check(&good, &p).is_empty());
        let mut v: serde_json::Value = serde_json::from_str(&good).unwrap();
        let cell = &mut v["pages"][0]["lines"][0]["cells"][0]["pieces"];
        cell[1]["text"] = "Asha".into();
        assert!(check(&v.to_string(), &p)[0].contains("Asha"));
        v["pages"][0]["lines"][0]["cells"][0]["pieces"][1]["kind"] = "kept".into();
        assert!(check(&v.to_string(), &p)[0].contains("marked as kept"));
        let mut v: serde_json::Value = serde_json::from_str(&good).unwrap();
        v["note"] = "from my bank".into();
        assert!(check(&v.to_string(), &p)[0].contains("not a layout twin"));
        assert!(!check("{}", &p).is_empty());
    }

    #[test]
    fn identity_documents_and_scans_are_refused() {
        let mut p = one_line(&["REPUBLIC OF NOWHERE PASSPORT"]);
        p[0].lines[0].top = 20.0;
        let no = |p: &[PageText]| make(p, &packs(), &Default::default()).unwrap_err();
        assert!(matches!(no(&p), TwinError::Identity));
        let mrz = one_line(&["P<UTOSPECIMEN<<ASHA<<<<<<<<<<<"]);
        assert!(matches!(no(&mrz), TwinError::Identity));
        p[0].lines.clear();
        assert!(matches!(no(&p), TwinError::NoText(1)));
    }
}
