//! Reading a document: sort it (what it is, from whom, which account, which period) and extract
//! its facts, from the laid-out page text. Rules only; no model.
//!
//! Every value carries the page and line it was read from. A value that is not printed is left
//! out (`not evidenced`), never guessed. Arithmetic (statement checks) is done here in code.

use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};
use regex::Regex;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::amount::{Amount, Currency};
use crate::model::{AccountKind, DocumentType};
use crate::pdf::{Cell, Line, PageText};
use crate::taxyear::Jurisdiction;

/// Version of these rules, recorded in provenance.
pub const RULES_VERSION: &str = "pramanam-rules 4";

/// Where on the page a value was read.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Loc {
    pub page: u32,
    /// 0-based line index on the page, as [`PageText::lines`] lists them.
    pub line: usize,
    pub x0: f32,
    pub top: f32,
    pub x1: f32,
    pub bottom: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Found<T> {
    pub value: T,
    /// The text it was read from.
    pub printed: String,
    pub at: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Confidence {
    High,
    Low,
}

/// A labelled value from a document, e.g. `closing_balance` = `71,218.45` on page 1 line 13.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fact {
    pub field: String,
    pub printed: String,
    /// Parsed amount, when the field is money.
    pub value: Option<Decimal>,
    /// The day, when the field is a date whose day and month are certain.
    pub date: Option<NaiveDate>,
    pub at: Loc,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Txn {
    pub date: NaiveDate,
    pub date_printed: String,
    pub description: String,
    pub debit: Option<Found<Decimal>>,
    pub credit: Option<Found<Decimal>>,
    pub balance: Option<Found<Decimal>>,
    pub at: Loc,
}

/// A deterministic check on the numbers read.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    /// The arithmetic, spelled out.
    pub detail: String,
}

/// What the rules made of a document.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reading {
    pub doc_type: DocumentType,
    pub confidence: Confidence,
    /// Why, in plain words.
    pub reasons: Vec<String>,
    /// Problems that need the user (missing period, totals that do not add up, ...).
    pub concerns: Vec<String>,
    pub jurisdiction: Option<Jurisdiction>,
    pub currency: Option<Currency>,
    pub institution: Option<Found<String>>,
    pub account_last4: Option<Found<String>>,
    pub account_kind: Option<AccountKind>,
    pub period: Option<Found<(NaiveDate, NaiveDate)>>,
    pub facts: Vec<Fact>,
    pub transactions: Vec<Txn>,
    pub checks: Vec<Check>,
    /// Pages with no text layer (scans).
    pub pages_without_text: Vec<u32>,
    pub pages: u32,
    /// The institution is the user's earlier answer for this layout, not printed text.
    pub institution_from_user: bool,
    /// What the reader found, structurally (column roles, counts), for the log. Never contains
    /// document text.
    pub diagnostics: Vec<String>,
    /// What the document says, generically (read by the model).
    pub meta: crate::meta::DocMeta,
}

/// What the user taught Pramanam earlier: documents whose heading matches `key` are `doc_type`
/// from `institution`.
#[derive(Clone, Debug, PartialEq)]
pub struct Example {
    pub key: String,
    pub doc_type: DocumentType,
    pub institution: Option<String>,
}

/// Things the reader may recognise by name: institutions the user named before.
#[derive(Clone, Debug, Default)]
pub struct Knowledge {
    pub institutions: Vec<String>,
    pub examples: Vec<Example>,
    /// The user said what this document is: read it as that.
    pub doc_type: Option<DocumentType>,
    /// The user said which country it is from.
    pub jurisdiction: Option<Jurisdiction>,
}

/// Read a document from its pages.
pub fn read(pages: &[PageText], known: &Knowledge) -> Reading {
    let doc = Doc::new(pages);
    let key = heading_key(pages);
    let example = key
        .as_ref()
        .and_then(|k| known.examples.iter().find(|e| &e.key == k));

    let mut reasons = Vec::new();
    let (mut doc_type, mut confidence) = if let Some(t) = known.doc_type {
        reasons.push(format!("You confirmed it as: {}", t.label()));
        (t, Confidence::High)
    } else if let Some(e) = example {
        reasons.push("You confirmed a document with this heading before".to_owned());
        (e.doc_type, Confidence::High)
    } else {
        classify(&doc, &mut reasons)
    };

    let jurisdiction = known
        .jurisdiction
        .or(doc_type.jurisdiction())
        .or_else(|| jurisdiction_of(&doc));
    let order = date_order(&doc, jurisdiction);

    // Balances and transaction tables are looked for whatever the type, unless it is a tax
    // form: the numbers are on the page whether or not the words were recognised.
    let mut facts = Vec::new();
    let mut transactions = Vec::new();
    let mut diagnostics = Vec::new();
    let is_form = !matches!(
        doc_type,
        DocumentType::BankStatement | DocumentType::BrokerageStatement | DocumentType::Other
    );
    if is_form {
        form_facts(&doc, doc_type, &mut facts);
    } else {
        statement_facts(&doc, &mut facts, &mut diagnostics);
        transactions = statement_transactions(&doc, order, &mut diagnostics);
    }
    let mut from_table = false;
    if doc_type == DocumentType::Other && looks_like_statement(&facts, &transactions) {
        doc_type = DocumentType::BankStatement;
        from_table = true;
        reasons.push(format!(
            "Has a table of {} dated transactions with balances",
            transactions.len()
        ));
    }

    // Tax forms are in their country's currency by law; statements must say so themselves.
    let currency = currency_of(&doc, jurisdiction).or_else(|| match doc_type.jurisdiction() {
        Some(Jurisdiction::India) => "INR".parse().ok(),
        Some(Jurisdiction::UnitedStates) => "USD".parse().ok(),
        Some(Jurisdiction::Canada) => "CAD".parse().ok(),
        None => None,
    });

    let mut institution_from_user = false;
    let mut institution = example
        .and_then(|e| e.institution.clone())
        .and_then(|name| {
            doc.find_text(&name).map(|at| Found {
                printed: name.clone(),
                value: name,
                at,
            })
        })
        .or_else(|| known_institution(&doc, &known.institutions))
        .or_else(|| ifsc_institution(&doc))
        .or_else(|| labelled_institution(&doc))
        .or_else(|| heading_institution(&doc));
    if institution.is_none() {
        // The user named it for this layout, but the name is not printed: still the user's word.
        if let Some(name) = example.and_then(|e| e.institution.clone()) {
            institution = Some(Found {
                printed: name.clone(),
                value: name,
                at: doc.first_loc(),
            });
            institution_from_user = true;
        }
    }

    let account_last4 = account_number(&doc);
    let account_kind = account_kind_of(&doc, doc_type);
    let period = period_of(&doc, doc_type, order);

    let mut checks = Vec::new();
    if matches!(
        doc_type,
        DocumentType::BankStatement | DocumentType::BrokerageStatement
    ) {
        let indian = currency.as_ref().is_some_and(|c| c.as_str() == "INR");
        checks = statement_checks(&facts, &transactions, indian);
    }
    if from_table {
        // Recognised by its numbers alone: sure only when the arithmetic holds.
        let all_ok = !checks.is_empty() && checks.iter().all(|c| c.ok);
        confidence = if all_ok && transactions.len() >= 3 {
            Confidence::High
        } else {
            Confidence::Low
        };
    }

    let mut concerns = Vec::new();
    if pages.iter().all(|p| p.lines.is_empty()) {
        concerns.push(
            "This looks like a scan: it has no text to read. Reading scans needs OCR, which is not built yet."
                .to_owned(),
        );
        confidence = Confidence::Low;
    } else if doc_type == DocumentType::Other {
        concerns.push("Pramanam does not recognise this kind of document.".to_owned());
        confidence = Confidence::Low;
    } else {
        if institution.is_none() {
            concerns.push("No institution name found on the document.".to_owned());
        }
        if period.is_none() {
            concerns.push("No period or year printed on the document.".to_owned());
        }
        for c in checks.iter().filter(|c| !c.ok) {
            concerns.push(c.detail.clone());
        }
    }
    diagnostics.push(format!(
        "{} page(s), {} text line(s); facts: [{}]; {} transaction(s); account no. {}",
        pages.len(),
        pages.iter().map(|p| p.lines.len()).sum::<usize>(),
        facts
            .iter()
            .map(|f| f.field.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        transactions.len(),
        if account_last4.is_some() {
            "found"
        } else {
            "not found"
        }
    ));

    Reading {
        doc_type,
        confidence,
        reasons,
        concerns,
        jurisdiction,
        currency,
        institution,
        account_last4,
        account_kind,
        period,
        facts,
        transactions,
        checks,
        pages_without_text: pages
            .iter()
            .filter(|p| p.lines.is_empty())
            .map(|p| p.page)
            .collect(),
        pages: u32::try_from(pages.len()).unwrap_or(u32::MAX),
        institution_from_user,
        diagnostics,
        meta: Default::default(),
    }
}

/// Dated rows with balances, or an opening and a closing balance around some rows.
fn looks_like_statement(facts: &[Fact], txns: &[Txn]) -> bool {
    let has = |f: &str| facts.iter().any(|x| x.field == f);
    let with_balance = txns.iter().filter(|t| t.balance.is_some()).count();
    with_balance >= 2 || (has("opening_balance") && has("closing_balance") && !txns.is_empty())
}

impl Reading {
    /// What the rules may contribute when the model extracts: the kind of document (a hint),
    /// page facts, the heading key, and an institution the user taught for this layout.
    pub fn hint_only(&self) -> Reading {
        Reading {
            doc_type: self.doc_type,
            confidence: Confidence::Low,
            reasons: self
                .reasons
                .iter()
                .filter(|r| r.starts_with("heading:") || r.starts_with("You confirmed"))
                .cloned()
                .collect(),
            concerns: Vec::new(),
            jurisdiction: self.jurisdiction,
            currency: self.currency.clone(),
            institution: self
                .institution
                .clone()
                .filter(|_| self.institution_from_user),
            account_last4: None,
            account_kind: None,
            period: None,
            facts: Vec::new(),
            transactions: Vec::new(),
            checks: Vec::new(),
            pages_without_text: self.pages_without_text.clone(),
            pages: self.pages,
            institution_from_user: self.institution_from_user,
            diagnostics: Vec::new(),
            meta: Default::default(),
        }
    }

    /// Filed without asking: sure of the type and nothing needs the user.
    pub fn is_confident(&self) -> bool {
        self.confidence == Confidence::High && self.concerns.is_empty()
    }
}

/// The document's first heading, normalised: the key for what the user taught us.
pub fn heading_key(pages: &[PageText]) -> Option<String> {
    let first = pages.first()?.lines.first()?;
    let key = compact(&strip_specimen(&first.text()));
    (key.len() >= 4).then_some(key)
}

// ---------------------------------------------------------------------------------------------
// Document text helpers

struct Doc<'a> {
    pages: &'a [PageText],
    /// Lowercased full text, apostrophes normalised.
    lower: String,
}

impl<'a> Doc<'a> {
    fn new(pages: &'a [PageText]) -> Self {
        let lower = pages
            .iter()
            .map(PageText::text)
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            pages,
            lower: normalise(&lower).to_lowercase(),
        }
    }

    fn has(&self, needle: &str) -> bool {
        self.lower.contains(needle)
    }

    fn lines(&self) -> impl Iterator<Item = (Loc, &'a Line)> + '_ {
        self.pages.iter().flat_map(|p| {
            p.lines
                .iter()
                .enumerate()
                .map(move |(i, l)| (line_loc(p.page, i, l), l))
        })
    }

    fn first_loc(&self) -> Loc {
        self.lines().next().map(|(l, _)| l).unwrap_or(Loc {
            page: 1,
            line: 0,
            x0: 0.0,
            top: 0.0,
            x1: 0.0,
            bottom: 0.0,
        })
    }

    fn find_text(&self, needle: &str) -> Option<Loc> {
        let n = compact(needle);
        if n.is_empty() {
            return None;
        }
        self.lines()
            .find(|(_, l)| compact(&l.text()).contains(&n))
            .map(|(loc, _)| loc)
    }
}

pub(crate) fn line_loc(page: u32, i: usize, l: &Line) -> Loc {
    let x0 = l.cells.first().map(|c| c.x0).unwrap_or(0.0);
    let x1 = l.cells.last().map(|c| c.x1).unwrap_or(0.0);
    Loc {
        page,
        line: i,
        x0,
        top: l.top,
        x1,
        bottom: l.bottom,
    }
}

fn cell_loc(line: &Loc, c: &Cell) -> Loc {
    Loc {
        x0: c.x0,
        x1: c.x1,
        ..line.clone()
    }
}

fn normalise(s: &str) -> String {
    s.replace(['\u{2019}', '\u{2018}'], "'")
        .replace(['\u{2013}', '\u{2014}'], "-")
}

pub(crate) fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn strip_specimen(s: &str) -> String {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s*[-–]?\s*specimen\s*").expect("regex"));
    RE.replace_all(s, " ").trim().to_owned()
}

// ---------------------------------------------------------------------------------------------
// Sorting

struct Rule {
    doc_type: DocumentType,
    /// (phrase, weight, reason)
    cues: &'static [(&'static str, i32)],
}

const RULES: &[Rule] = &[
    Rule {
        doc_type: DocumentType::BankStatement,
        cues: &[
            ("statement of account", 3),
            ("account statement", 3),
            ("bank statement", 3),
            ("opening balance", 1),
            ("closing balance", 1),
            ("ifsc", 1),
            ("routing number", 1),
            ("withdrawals", 1),
            ("deposits", 1),
            ("balance b/f", 1),
        ],
    },
    Rule {
        doc_type: DocumentType::Form16,
        cues: &[
            ("form no. 16", 3),
            ("form 16", 3),
            ("section 203", 1),
            ("tan of the deductor", 1),
            ("deducted at source on salary", 1),
        ],
    },
    Rule {
        doc_type: DocumentType::Form26As,
        cues: &[("form 26as", 3), ("annual tax statement", 3), ("26as", 1)],
    },
    Rule {
        doc_type: DocumentType::AnnualInformationStatement,
        cues: &[("annual information statement", 4)],
    },
    Rule {
        doc_type: DocumentType::MutualFundCas,
        cues: &[
            ("consolidated account statement", 3),
            ("folio", 1),
            ("nav", 1),
        ],
    },
    Rule {
        doc_type: DocumentType::W2,
        cues: &[("wage and tax statement", 3), ("form w-2", 3), ("w-2", 1)],
    },
    Rule {
        doc_type: DocumentType::Form1099Int,
        cues: &[("1099-int", 3), ("interest income", 1)],
    },
    Rule {
        doc_type: DocumentType::Form1099Div,
        cues: &[("1099-div", 3), ("dividends and distributions", 1)],
    },
    Rule {
        doc_type: DocumentType::Form1099B,
        cues: &[("1099-b", 3), ("proceeds from broker", 1)],
    },
    Rule {
        doc_type: DocumentType::T4,
        cues: &[("statement of remuneration paid", 3), ("t4", 1)],
    },
    Rule {
        doc_type: DocumentType::T5,
        cues: &[("statement of investment income", 3), ("t5", 1)],
    },
];

fn classify(doc: &Doc, reasons: &mut Vec<String>) -> (DocumentType, Confidence) {
    let mut scored: Vec<(i32, &Rule, Vec<&str>)> = RULES
        .iter()
        .map(|r| {
            let hits: Vec<&str> = r
                .cues
                .iter()
                .filter(|(p, _)| contains_word(&doc.lower, p))
                .map(|(p, _)| *p)
                .collect();
            let score = r
                .cues
                .iter()
                .filter(|(p, _)| hits.contains(p))
                .map(|(_, w)| *w)
                .sum();
            (score, r, hits)
        })
        .collect();
    scored.sort_by_key(|x| std::cmp::Reverse(x.0));
    let (best, rule, hits) = &scored[0];
    let second = scored.get(1).map(|s| s.0).unwrap_or(0);
    if *best < 2 {
        return (DocumentType::Other, Confidence::Low);
    }
    reasons.push(format!(
        "Found {}",
        hits.iter()
            .map(|h| format!("\u{201c}{h}\u{201d}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let sure = *best >= 3 && best - second >= 2;
    (
        rule.doc_type,
        if sure {
            Confidence::High
        } else {
            Confidence::Low
        },
    )
}

/// `needle` in `hay` not glued to letters or digits on either side ("t4" must not match "t40").
fn contains_word(hay: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        let start = from + i;
        let end = start + needle.len();
        let before = hay[..start].chars().next_back();
        let after = hay[end..].chars().next();
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        if edge(before) && edge(after) {
            return true;
        }
        from = start + needle.len().max(1);
    }
    false
}

/// "Rs." itself, not the end of "customers."
fn says_rs(doc: &Doc) -> bool {
    static RS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\brs\.").expect("regex"));
    RS.is_match(&doc.lower)
}

/// The country whose official marks the pages print: its deposit insurer, market regulator, tax
/// authority or bank code. Only one country's institutions carry them, so they settle the
/// question; `None` with none, or with two countries' marks.
pub(crate) fn country_mark(pages: &[PageText]) -> Option<Jurisdiction> {
    const MARKS: [(Jurisdiction, &[&str]); 3] = [
        (
            Jurisdiction::India,
            &["ifsc", "gstin", "reserve bank of india"],
        ),
        (
            Jurisdiction::UnitedStates,
            &["fdic", "sipc", "finra", "internal revenue service"],
        ),
        (
            Jurisdiction::Canada,
            &["cdic", "cipf", "ciro", "canada revenue agency"],
        ),
    ];
    let doc = Doc::new(pages);
    let mut found = MARKS
        .iter()
        .filter(|(_, marks)| marks.iter().any(|m| contains_word(&doc.lower, m)))
        .map(|(j, _)| *j);
    found.next().filter(|_| found.next().is_none())
}

/// Plainly a bank account's statement by its own words: named as one, with an opening and a
/// closing balance, and nothing that a loan, card, deposit or fund statement would say.
pub(crate) fn plain_bank_statement(pages: &[PageText]) -> bool {
    let doc = Doc::new(pages);
    let any = |words: &[&str]| words.iter().any(|w| contains_word(&doc.lower, w));
    classify(&doc, &mut Vec::new()) == (DocumentType::BankStatement, Confidence::High)
        && any(&["opening balance", "beginning balance"])
        && any(&["closing balance", "ending balance"])
        && !any(&[
            "loan",
            "mortgage",
            "credit card",
            "credit limit",
            "minimum payment",
            "fixed deposit",
            "term deposit",
            "folio",
            "demat",
            "securities",
            "portfolio",
        ])
}

fn jurisdiction_of(doc: &Doc) -> Option<Jurisdiction> {
    let india = ["ifsc", "inr", "pan:", "gstin"]
        .iter()
        .filter(|c| contains_word(&doc.lower, c))
        .count()
        + usize::from(doc.has("\u{20b9}"))
        + usize::from(says_rs(doc));
    let us = [
        "routing number",
        "usd",
        "aba",
        "fdic",
        "sipc",
        "finra",
        "n.a.",
    ]
    .iter()
    .filter(|c| contains_word(&doc.lower, c))
    .count();
    let ca = [
        "transit", "cad", "cdic", "cipf", "ciro", "rrsp", "tfsa", "sin:",
    ]
    .iter()
    .filter(|c| contains_word(&doc.lower, c))
    .count();
    let best = india.max(us).max(ca);
    if best == 0 {
        return None;
    }
    // Only when one country clearly wins.
    match (india == best, us == best, ca == best) {
        (true, false, false) => Some(Jurisdiction::India),
        (false, true, false) => Some(Jurisdiction::UnitedStates),
        (false, false, true) => Some(Jurisdiction::Canada),
        _ => None,
    }
}

fn currency_of(doc: &Doc, j: Option<Jurisdiction>) -> Option<Currency> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"currency\s*:?\s*([a-z]{3})\b").expect("regex"));
    if let Some(c) = RE.captures(&doc.lower) {
        if let Ok(cur) = c[1].to_uppercase().parse() {
            return Some(cur);
        }
    }
    let code = |s: &str| s.parse::<Currency>().ok();
    if doc.has("\u{20b9}") || contains_word(&doc.lower, "inr") || says_rs(doc) {
        return code("INR");
    }
    if doc.has("$") {
        // A dollar sign needs the country to say which dollar, and a page that also names the
        // other one (a US dollar account in Canada) is left for the model to tell.
        let names = |code: &str, sign: &str| contains_word(&doc.lower, code) || doc.has(sign);
        return match j {
            Some(Jurisdiction::UnitedStates) if !names("cad", "c$") => code("USD"),
            Some(Jurisdiction::Canada) if !names("usd", "us$") => code("CAD"),
            _ => None,
        };
    }
    None
}

fn known_institution(doc: &Doc, names: &[String]) -> Option<Found<String>> {
    let mut best: Option<Found<String>> = None;
    for n in names {
        if compact(n).len() < 3 {
            continue;
        }
        if let Some(at) = doc.find_text(n) {
            if best
                .as_ref()
                .is_none_or(|b| compact(&b.value).len() < compact(n).len())
            {
                best = Some(Found {
                    value: n.clone(),
                    printed: n.clone(),
                    at,
                });
            }
        }
    }
    best
}

fn labelled_institution(doc: &Doc) -> Option<Found<String>> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^(?:payer'?s name|payer|name and address of the employer|name of the employer|employer'?s name|employer|bank name|name of the bank|issuer)\s*:\s*(.+)$",
        )
        .expect("regex")
    });
    for (loc, line) in doc.lines() {
        for c in &line.cells {
            let text = normalise(&c.text);
            if let Some(m) = RE.captures(&text) {
                let name = m[1].split(',').next().unwrap_or("").trim().to_owned();
                if name.len() >= 3 {
                    return Some(Found {
                        printed: c.text.clone(),
                        value: name,
                        at: cell_loc(&loc, c),
                    });
                }
            }
        }
    }
    None
}

fn heading_institution(doc: &Doc) -> Option<Found<String>> {
    const WORDS: &[&str] = &[
        "bank",
        "securities",
        "financial",
        "credit union",
        "co-operative",
        "cooperative",
        "trust company",
        "investments",
        "brokerage",
        "mutual fund",
        "asset management",
        "insurance",
        "capital",
    ];
    let page = doc.pages.first()?;
    for (i, line) in page.lines.iter().enumerate().take(6) {
        let loc = line_loc(page.page, i, line);
        for c in &line.cells {
            let text = strip_specimen(&normalise(&c.text));
            let lower = text.to_lowercase();
            if !WORDS.iter().any(|w| contains_word(&lower, w)) || lower.contains(':') {
                continue;
            }
            let name = text
                .split(" - ")
                .next()
                .unwrap_or(&text)
                .trim()
                .trim_end_matches(['-', ',', ' '])
                .to_owned();
            if name.len() >= 3 && name.len() <= 80 {
                return Some(Found {
                    printed: c.text.clone(),
                    value: name,
                    at: cell_loc(&loc, c),
                });
            }
        }
    }
    None
}

fn account_number(doc: &Doc) -> Option<Found<String>> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:account|a/c|acct|card)\.?\s*(?:no\.?|number|#)?\s*[:\-]?\s*([x*\u{2022}0-9][x*\u{2022}0-9 \-]{3,})",
        )
        .expect("regex")
    });
    for (loc, line) in doc.lines() {
        for (i, c) in line.cells.iter().enumerate() {
            // The label and the number may be one cell or two neighbours ("Account No" | "1234").
            let next = line.cells.get(i + 1);
            let joined = next.map(|n| format!("{} {}", c.text, n.text));
            for (text, end) in [(Some(c.text.clone()), c), (joined, next.unwrap_or(c))] {
                let Some(text) = text else { continue };
                let Some(m) = RE.captures(&text) else {
                    continue;
                };
                let digits: String = m[1].chars().filter(char::is_ascii_digit).collect();
                let tail: String = m[1].trim().chars().rev().take(4).collect();
                if digits.len() >= 4 && tail.chars().all(|ch| ch.is_ascii_digit()) {
                    let last4: String = tail.chars().rev().collect();
                    return Some(Found {
                        value: last4,
                        printed: text.trim().to_owned(),
                        at: Loc {
                            x0: c.x0,
                            x1: end.x1,
                            ..loc.clone()
                        },
                    });
                }
            }
        }
    }
    None
}

/// Indian banks by the first four letters of their IFSC (assigned by the RBI). The code is
/// printed on the statement; the name is looked up, not guessed.
const IFSC_BANKS: &[(&str, &str)] = &[
    ("SBIN", "State Bank of India"),
    ("HDFC", "HDFC Bank"),
    ("ICIC", "ICICI Bank"),
    ("UTIB", "Axis Bank"),
    ("KKBK", "Kotak Mahindra Bank"),
    ("PUNB", "Punjab National Bank"),
    ("BARB", "Bank of Baroda"),
    ("CNRB", "Canara Bank"),
    ("UBIN", "Union Bank of India"),
    ("IOBA", "Indian Overseas Bank"),
    ("IDIB", "Indian Bank"),
    ("BKID", "Bank of India"),
    ("MAHB", "Bank of Maharashtra"),
    ("CBIN", "Central Bank of India"),
    ("UCBA", "UCO Bank"),
    ("PSIB", "Punjab & Sind Bank"),
    ("YESB", "Yes Bank"),
    ("INDB", "IndusInd Bank"),
    ("IDFB", "IDFC First Bank"),
    ("FDRL", "Federal Bank"),
    ("KARB", "Karnataka Bank"),
    ("SIBL", "South Indian Bank"),
    ("CIUB", "City Union Bank"),
    ("TMBL", "Tamilnad Mercantile Bank"),
    ("KVBL", "Karur Vysya Bank"),
    ("RATN", "RBL Bank"),
    ("AUBL", "AU Small Finance Bank"),
    ("BDBL", "Bandhan Bank"),
    ("DBSS", "DBS Bank India"),
    ("SCBL", "Standard Chartered Bank"),
    ("HSBC", "HSBC"),
    ("CITI", "Citibank"),
    ("DLXB", "Dhanlaxmi Bank"),
    ("JAKA", "Jammu & Kashmir Bank"),
    ("ESFB", "Equitas Small Finance Bank"),
];

/// The bank named by an IFSC printed next to an "IFSC" label (not one in a narration, which
/// would be the other party's bank).
fn ifsc_institution(doc: &Doc) -> Option<Found<String>> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([A-Z]{4})0[A-Z0-9]{6}\b").expect("regex"));
    for (loc, line) in doc.lines() {
        let text = line.text();
        if !text.to_lowercase().contains("ifsc") {
            continue;
        }
        let Some(m) = RE.captures(&text) else {
            continue;
        };
        let code = m.get(0).map(|x| x.as_str()).unwrap_or_default();
        if let Some((_, name)) = IFSC_BANKS.iter().find(|(p, _)| *p == &m[1]) {
            let at = line
                .cells
                .iter()
                .find(|c| c.text.contains(code))
                .map(|c| cell_loc(&loc, c))
                .unwrap_or(loc);
            return Some(Found {
                value: (*name).to_owned(),
                printed: format!("IFSC {code}"),
                at,
            });
        }
    }
    None
}

fn account_kind_of(doc: &Doc, t: DocumentType) -> Option<AccountKind> {
    match t {
        DocumentType::BankStatement => {
            if contains_word(&doc.lower, "credit card") {
                Some(AccountKind::Card)
            } else if contains_word(&doc.lower, "loan") {
                Some(AccountKind::Loan)
            } else {
                Some(AccountKind::Bank)
            }
        }
        DocumentType::BrokerageStatement | DocumentType::Form1099B => Some(AccountKind::Brokerage),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Dates

/// How a numeric date like 03/04/2024 is to be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateOrder {
    DayFirst,
    MonthFirst,
    /// Not known: ambiguous numeric dates are not read.
    Unknown,
}

static DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(\d{4}-\d{1,2}-\d{1,2}|\d{1,2}[-/. ]\d{1,2}[-/. ]\d{2,4}|\d{1,2}[-/ ](?:jan|feb|mar|apr|may|jun|jul|aug|sep|sept|oct|nov|dec)[a-z]*\.?[-/ ,]+\d{2,4}|(?:jan|feb|mar|apr|may|jun|jul|aug|sep|sept|oct|nov|dec)[a-z]*\.? \d{1,2},? \d{4})\b",
    )
    .expect("regex")
});

/// The order of day and month in this document's numeric dates.
pub(crate) fn date_order_of(pages: &[PageText], j: Option<Jurisdiction>) -> DateOrder {
    date_order(&Doc::new(pages), j)
}

/// The currency the document states, or the country's when it only prints a symbol.
pub(crate) fn currency_in(pages: &[PageText], j: Option<Jurisdiction>) -> Option<Currency> {
    currency_of(&Doc::new(pages), j)
}

/// Use evidence in the document itself (a day above 12) before falling back on the country.
fn date_order(doc: &Doc, j: Option<Jurisdiction>) -> DateOrder {
    static NUM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(\d{1,2})[-/.](\d{1,2})[-/.](\d{2,4})\b").expect("regex"));
    let (mut day_first, mut month_first) = (false, false);
    for m in NUM.captures_iter(&doc.lower) {
        let a: u32 = m[1].parse().unwrap_or(0);
        let b: u32 = m[2].parse().unwrap_or(0);
        if a > 12 && b <= 12 {
            day_first = true;
        }
        if b > 12 && a <= 12 {
            month_first = true;
        }
    }
    if !day_first && !month_first {
        // Rows often print the day and month alone ("03/20"), first on the line.
        static ROW: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?m)^\s*(\d{1,2})[-/](\d{1,2})(?:\s|$)").expect("regex"));
        for m in ROW.captures_iter(&doc.lower) {
            let (a, b): (u32, u32) = (m[1].parse().unwrap_or(0), m[2].parse().unwrap_or(0));
            day_first |= (13..=31).contains(&a) && (1..=12).contains(&b);
            month_first |= (13..=31).contains(&b) && (1..=12).contains(&a);
        }
    }
    match (day_first, month_first) {
        (true, false) => DateOrder::DayFirst,
        (false, true) => DateOrder::MonthFirst,
        _ => match j {
            Some(Jurisdiction::India) => DateOrder::DayFirst,
            Some(Jurisdiction::UnitedStates) => DateOrder::MonthFirst,
            _ => DateOrder::Unknown,
        },
    }
}

fn month_of(s: &str) -> Option<u32> {
    const M: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let s = s.to_lowercase();
    M.iter()
        .position(|m| s.starts_with(m))
        .map(|i| u32::try_from(i + 1).unwrap_or(0))
}

fn full_year(y: i32) -> i32 {
    if y < 100 { 2000 + y } else { y }
}

/// Parse one printed date. Ambiguous numeric dates need a known [`DateOrder`].
pub fn parse_date(s: &str, order: DateOrder) -> Option<NaiveDate> {
    let s = s.trim().trim_end_matches(',');
    let parts: Vec<&str> = s
        .split(['-', '/', '.', ' ', ','])
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() != 3 {
        return None;
    }
    let num = |p: &str| p.parse::<i32>().ok();
    let ymd = |y: i32, m: u32, d: u32| NaiveDate::from_ymd_opt(full_year(y), m, d);
    if parts[0].len() == 4 {
        let (y, m, d) = (num(parts[0])?, num(parts[1])?, num(parts[2])?);
        return ymd(y, u32::try_from(m).ok()?, u32::try_from(d).ok()?);
    }
    if let Some(m) = month_of(parts[1]).filter(|_| parts[1].chars().any(char::is_alphabetic)) {
        let d = u32::try_from(num(parts[0])?).ok()?;
        return ymd(num(parts[2])?, m, d);
    }
    if let Some(m) = month_of(parts[0]).filter(|_| parts[0].chars().any(char::is_alphabetic)) {
        let d = u32::try_from(num(parts[1])?).ok()?;
        return ymd(num(parts[2])?, m, d);
    }
    let (a, b, y) = (
        u32::try_from(num(parts[0])?).ok()?,
        u32::try_from(num(parts[1])?).ok()?,
        num(parts[2])?,
    );
    let (d, m) = if a > 12 {
        (a, b)
    } else if b > 12 {
        (b, a)
    } else if a == b {
        (a, b)
    } else {
        match order {
            DateOrder::DayFirst => (a, b),
            DateOrder::MonthFirst => (b, a),
            DateOrder::Unknown => return None,
        }
    };
    ymd(y, m, d)
}

pub(crate) fn dates_in(s: &str, order: DateOrder) -> Vec<(NaiveDate, String)> {
    DATE_RE
        .find_iter(s)
        .filter_map(|m| parse_date(m.as_str(), order).map(|d| (d, m.as_str().to_owned())))
        .collect()
}

fn period_of(
    doc: &Doc,
    t: DocumentType,
    order: DateOrder,
) -> Option<Found<(NaiveDate, NaiveDate)>> {
    static AY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)assessment year\s*:?\s*(\d{4})\s*-\s*(\d{2,4})").expect("regex")
    });
    static FY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:financial year|\bf\.?y\.?)\s*:?\s*(\d{4})\s*-\s*(\d{2,4})")
            .expect("regex")
    });
    static CAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:calendar year|tax year|for year)\s*:?\s*(\d{4})\b").expect("regex")
    });
    static YEAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(20\d{2}|19\d{2})\b").expect("regex"));
    let ymd = |y, m, d| NaiveDate::from_ymd_opt(y, m, d);

    // 1. A line that prints a period, or "from ... to ...".
    for (loc, line) in doc.lines() {
        let text = normalise(&line.text());
        let lower = text.to_lowercase();
        if lower.contains("period") || lower.contains("from") || lower.contains("statement date") {
            let ds = dates_in(&text, order);
            if ds.len() >= 2 && ds[0].0 <= ds[ds.len() - 1].0 {
                return Some(Found {
                    value: (ds[0].0, ds[ds.len() - 1].0),
                    printed: text,
                    at: loc,
                });
            }
        }
    }
    // 2. Indian assessment / financial year (code turns it into dates).
    for (loc, line) in doc.lines() {
        let text = line.text();
        if let Some(m) = AY.captures(&text) {
            let ay: i32 = m[1].parse().ok()?;
            return Some(Found {
                value: (ymd(ay - 1, 4, 1)?, ymd(ay, 3, 31)?),
                printed: m[0].to_owned(),
                at: loc,
            });
        }
        if let Some(m) = FY.captures(&text) {
            let fy: i32 = m[1].parse().ok()?;
            return Some(Found {
                value: (ymd(fy, 4, 1)?, ymd(fy + 1, 3, 31)?),
                printed: m[0].to_owned(),
                at: loc,
            });
        }
    }
    // 3. Calendar-year forms (US, Canada).
    if matches!(
        t.jurisdiction(),
        Some(Jurisdiction::UnitedStates | Jurisdiction::Canada)
    ) {
        for (loc, line) in doc.lines() {
            let text = line.text();
            if let Some(m) = CAL.captures(&text) {
                let y: i32 = m[1].parse().ok()?;
                return Some(Found {
                    value: (ymd(y, 1, 1)?, ymd(y, 12, 31)?),
                    printed: m[0].to_owned(),
                    at: loc,
                });
            }
        }
        // The form's title line usually carries the year ("Form 1099-INT ... 2024").
        let page = doc.pages.first()?;
        let (i, line) = page.lines.iter().enumerate().next()?;
        let text = line.text();
        if let Some(m) = YEAR.captures(&text) {
            let y: i32 = m[1].parse().ok()?;
            return Some(Found {
                value: (ymd(y, 1, 1)?, ymd(y, 12, 31)?),
                printed: m[0].to_owned(),
                at: line_loc(page.page, i, line),
            });
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Amounts

fn no_currency() -> Currency {
    "XXX".parse().expect("XXX is ISO 4217 'no currency'")
}

/// Parse a printed amount, allowing a trailing `Cr`/`Dr` (returned separately).
fn amount(s: &str) -> Option<(Decimal, Option<bool>)> {
    let t = s.trim();
    let lower = t.to_lowercase();
    let (body, cr) = if let Some(b) = lower.strip_suffix("cr") {
        (&t[..b.len()], Some(true))
    } else if let Some(b) = lower.strip_suffix("dr") {
        (&t[..b.len()], Some(false))
    } else {
        (t, None)
    };
    let body = body.trim().trim_end_matches('.').trim();
    if !body.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    // A money amount has a decimal point or digit grouping; bare integers are years or codes.
    if !body.contains('.') && !body.contains(',') {
        return None;
    }
    Amount::parse(body, no_currency())
        .ok()
        .map(|a| (a.value, cr))
}

fn last_amount(line: &Line, loc: &Loc) -> Option<(Found<Decimal>, Option<bool>)> {
    line.cells.iter().rev().find_map(|c| {
        amount(&c.text).map(|(v, cr)| {
            (
                Found {
                    value: v,
                    printed: c.text.clone(),
                    at: cell_loc(loc, c),
                },
                cr,
            )
        })
    })
}

// ---------------------------------------------------------------------------------------------
// Statements

/// Which balance a label names ("Opening Balance", "Balance B/F", "Closing Bal. as on ...").
fn balance_field(text: &str) -> Option<&'static str> {
    let t = text.to_lowercase();
    if t.split_whitespace().count() > 8 {
        return None;
    }
    let opening = [
        "opening balance",
        "opening bal",
        "balance b/f",
        "bal b/f",
        "brought forward",
        "previous balance",
    ];
    let closing = [
        "closing balance",
        "closing bal",
        "balance c/f",
        "bal c/f",
        "carried forward",
        "ending balance",
        "new balance",
    ];
    if opening.iter().any(|w| t.contains(w)) {
        Some("opening_balance")
    } else if closing.iter().any(|w| t.contains(w)) {
        Some("closing_balance")
    } else {
        None
    }
}

/// Labels in a statement's summary box: balances, and total debits / credits.
fn summary_field(text: &str) -> Option<&'static str> {
    if let Some(f) = balance_field(text) {
        return Some(f);
    }
    let t = text.to_lowercase();
    let words: Vec<&str> = t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty()
        || words.len() > 4
        || words
            .iter()
            .any(|w| ["count", "no", "number", "nos"].contains(w))
    {
        return None;
    }
    let has = |l: &[&str]| words.iter().any(|w| l.contains(w));
    if has(&["debit", "debits", "withdrawal", "withdrawals", "dr"]) {
        Some("total_debits")
    } else if has(&["credit", "credits", "deposit", "deposits", "cr"]) {
        Some("total_credits")
    } else {
        None
    }
}

/// The last amount printed in a cell's own text, e.g. "Opening Balance : ₹ 12,345.00 Cr".
fn amount_in_text(text: &str) -> Option<(Decimal, Option<bool>, String)> {
    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == ':' || c == '\u{20b9}')
        .filter(|t| !t.is_empty())
        .collect();
    let mut found = None;
    for (i, tok) in tokens.iter().enumerate() {
        let tok = tok.trim_start_matches("Rs.").trim_start_matches("INR");
        let next = tokens.get(i + 1).map(|n| n.to_lowercase());
        let with_side = match next.as_deref() {
            Some("cr") | Some("dr") => format!("{tok} {}", tokens[i + 1]),
            _ => tok.to_owned(),
        };
        if let Some((v, cr)) = amount(&with_side.replace(' ', "")) {
            found = Some((v, cr, with_side));
        }
    }
    found
}

fn statement_facts(doc: &Doc, facts: &mut Vec<Fact>, diag: &mut Vec<String>) {
    static TOTAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)total\s+(debits?|withdrawals?|credits?|deposits?)\s*:?\s*([\d,().]+\d)")
            .expect("regex")
    });
    let have = |facts: &Vec<Fact>, f: &str| facts.iter().any(|x| x.field == f);
    let push = |facts: &mut Vec<Fact>,
                field: &str,
                v: Decimal,
                cr: Option<bool>,
                printed: String,
                at: Loc| {
        let value = if cr == Some(false) && field.ends_with("balance") {
            -v
        } else {
            v
        };
        facts.push(Fact {
            date: None,
            field: field.to_owned(),
            printed,
            value: Some(value),
            at,
        });
    };
    let lines: Vec<(Loc, &Line)> = doc.lines().collect();
    for (idx, (loc, line)) in lines.iter().enumerate() {
        // A summary box: labels on this line, their values on the next.
        let labelled: Vec<(&Cell, &str)> = line
            .cells
            .iter()
            .filter_map(|c| summary_field(&c.text).map(|f| (c, f)))
            .collect();
        let no_amounts = line.cells.iter().all(|c| amount_in_text(&c.text).is_none());
        if labelled.len() >= 2 && no_amounts {
            if let Some((nloc, next)) = lines.get(idx + 1).filter(|(l, _)| l.page == loc.page) {
                let mut n = 0;
                for (lc, field) in &labelled {
                    if have(facts, field) {
                        continue;
                    }
                    let mid = (lc.x0 + lc.x1) / 2.0;
                    let best = next
                        .cells
                        .iter()
                        .filter_map(|c| amount_in_text(&c.text).map(|a| (c, a)))
                        .map(|(c, a)| {
                            let overlap = c.x1.min(lc.x1) - c.x0.max(lc.x0);
                            let d = if overlap > 0.0 {
                                -overlap
                            } else {
                                (mid - (c.x0 + c.x1) / 2.0).abs()
                            };
                            (d, c, a)
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0))
                        .filter(|(d, _, _)| *d < 60.0);
                    if let Some((_, c, (v, cr, printed))) = best {
                        push(facts, field, v, cr, printed, cell_loc(nloc, c));
                        n += 1;
                    }
                }
                if n > 0 {
                    diag.push(format!("summary box on p{} with {n} value(s)", loc.page));
                }
                continue;
            }
        }
        // A label with its value in the same cell or to its right.
        for (ci, c) in line.cells.iter().enumerate() {
            let Some(field) = balance_field(&c.text) else {
                continue;
            };
            if have(facts, field) {
                continue;
            }
            let own = amount_in_text(&c.text).map(|a| (a, c));
            let right = || {
                line.cells[ci + 1..]
                    .iter()
                    .find_map(|n| amount_in_text(&n.text).map(|a| (a, n)))
            };
            if let Some(((v, cr, printed), at)) = own.or_else(right) {
                push(facts, field, v, cr, printed, cell_loc(loc, at));
            }
        }
        for c in &line.cells {
            for m in TOTAL.captures_iter(&c.text) {
                let kind = m[1].to_lowercase();
                let field = if kind.starts_with("debit") || kind.starts_with("withdrawal") {
                    "total_debits"
                } else {
                    "total_credits"
                };
                if have(facts, field) {
                    continue;
                }
                if let Some((v, _)) = amount(&m[2]) {
                    push(facts, field, v, None, m[2].to_owned(), cell_loc(loc, c));
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Date,
    Description,
    Debit,
    Credit,
    Amount,
    Balance,
    Ignore,
}

/// What a table header cell names. Words, not exact strings: "Withdrawal Amt (₹)", "Debit(Dr)",
/// "Txn Date" and "Balance (INR)" all count.
fn header_role(s: &str) -> Option<Col> {
    let lower = s.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // Headers are short; a sentence that happens to contain "balance" is not one.
    if words.is_empty() || words.len() > 5 {
        return None;
    }
    let any = |list: &[&str]| words.iter().any(|w| list.contains(w));
    if lower.contains("value d")
        || lower.contains("s/n")
        || any(&[
            "chq",
            "cheque",
            "ref",
            "reference",
            "id",
            "instrument",
            "branch",
            "code",
            "sl",
            "sr",
            "serial",
            "utr",
            "mode",
        ])
    {
        return Some(Col::Ignore);
    }
    let debit = any(&[
        "debit",
        "debits",
        "withdrawal",
        "withdrawals",
        "dr",
        "payments",
    ]) || lower.contains("paid out");
    let credit = any(&["credit", "credits", "deposit", "deposits", "cr", "receipts"])
        || lower.contains("paid in");
    if any(&["balance", "bal"]) {
        Some(Col::Balance)
    } else if debit && credit {
        // One signed column ("Amount Dr/Cr").
        Some(Col::Amount)
    } else if debit {
        Some(Col::Debit)
    } else if credit {
        Some(Col::Credit)
    } else if any(&["amount", "amt"]) {
        Some(Col::Amount)
    } else if any(&["date", "dt"]) {
        Some(Col::Date)
    } else if any(&[
        "description",
        "narration",
        "particulars",
        "details",
        "remarks",
        "transaction",
        "transactions",
    ]) {
        Some(Col::Description)
    } else {
        None
    }
}

struct Header {
    cols: Vec<(Col, f32, f32)>,
}

impl Header {
    fn roles(&self) -> String {
        self.cols
            .iter()
            .map(|(c, _, _)| format!("{c:?}").to_lowercase())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The column a cell sits in, by overlap, else by nearest centre.
    fn col_at(&self, c: &Cell) -> Option<Col> {
        let mid = (c.x0 + c.x1) / 2.0;
        self.cols
            .iter()
            .map(|(r, x0, x1)| {
                let overlap = c.x1.min(*x1) - c.x0.max(*x0);
                let d = if overlap > 0.0 {
                    -overlap
                } else {
                    (mid - (x0 + x1) / 2.0).abs()
                };
                (d, *r)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .filter(|(d, _)| *d < 80.0)
            .map(|(_, r)| r)
    }
}

/// A header printed over two lines ("Withdrawal" above "Amount"): join cells that overlap.
fn two_line_header(top: &Line, below: &Line) -> Option<Header> {
    if below.top - top.bottom > (top.bottom - top.top) * 1.5 {
        return None;
    }
    let mut cells: Vec<Cell> = top.cells.clone();
    for b in &below.cells {
        match cells
            .iter_mut()
            .find(|c| b.x1.min(c.x1) - b.x0.max(c.x0) > 0.0)
        {
            Some(c) => {
                c.text = format!("{} {}", c.text, b.text);
                c.x0 = c.x0.min(b.x0);
                c.x1 = c.x1.max(b.x1);
            }
            None => cells.push(b.clone()),
        }
    }
    cells.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    table_header(&Line {
        top: top.top,
        bottom: below.bottom,
        cells,
    })
}

fn table_header(line: &Line) -> Option<Header> {
    let cols: Vec<(Col, f32, f32)> = line
        .cells
        .iter()
        .filter_map(|c| header_role(&c.text).map(|r| (r, c.x0, c.x1)))
        .collect();
    let has = |r: Col| cols.iter().any(|(c, _, _)| *c == r);
    let money = has(Col::Debit) || has(Col::Credit) || has(Col::Amount) || has(Col::Balance);
    (has(Col::Date) && money && cols.len() >= 3).then_some(Header { cols })
}

impl Header {
    /// The money column a right-aligned number belongs to.
    fn money_col(&self, c: &Cell) -> Option<Col> {
        let mid = (c.x0 + c.x1) / 2.0;
        self.cols
            .iter()
            .filter(|(r, _, _)| matches!(r, Col::Debit | Col::Credit | Col::Amount | Col::Balance))
            .map(|(r, x0, x1)| {
                let right = (c.x1 - x1).abs();
                let centre = (mid - (x0 + x1) / 2.0).abs();
                (right.min(centre), *r)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .filter(|(d, _)| *d < 60.0)
            .map(|(_, r)| r)
    }
}

/// The date a row starts with: in one of its first cells (a serial-number column may come
/// first), alone or followed by text in the same cell. Returns (date, printed, cell index, rest).
fn row_date(line: &Line, order: DateOrder) -> Option<(NaiveDate, String, usize, String)> {
    for (i, c) in line.cells.iter().enumerate().take(3) {
        if let Some(d) = parse_date(&c.text, order) {
            return Some((d, c.text.trim().to_owned(), i, String::new()));
        }
        if let Some(m) = DATE_RE.find(&c.text).filter(|m| m.start() == 0) {
            if let Some(d) = parse_date(m.as_str(), order) {
                return Some((
                    d,
                    m.as_str().to_owned(),
                    i,
                    c.text[m.end()..].trim().to_owned(),
                ));
            }
        }
        // Only a serial number may come before the date.
        if !c
            .text
            .trim()
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch == '.')
        {
            return None;
        }
    }
    None
}

fn statement_transactions(doc: &Doc, order: DateOrder, diag: &mut Vec<String>) -> Vec<Txn> {
    let mut out: Vec<Txn> = Vec::new();
    let mut headers = 0;
    let mut dated_without_header = 0;
    for page in doc.pages {
        let mut header: Option<Header> = None;
        let mut last_bottom = 0.0f32;
        let mut skip_next = false;
        for (i, line) in page.lines.iter().enumerate() {
            if std::mem::take(&mut skip_next) {
                continue;
            }
            let loc = line_loc(page.page, i, line);
            let found = table_header(line).map(|h| (h, false)).or_else(|| {
                page.lines
                    .get(i + 1)
                    .and_then(|n| two_line_header(line, n))
                    .map(|h| (h, true))
            });
            if let Some((h, two)) = found {
                if headers < 6 {
                    diag.push(format!(
                        "table header on p{} line {}{}: {}",
                        page.page,
                        i + 1,
                        if two { " (two lines)" } else { "" },
                        h.roles()
                    ));
                }
                headers += 1;
                header = Some(h);
                skip_next = two;
                last_bottom = if two {
                    page.lines[i + 1].bottom
                } else {
                    line.bottom
                };
                continue;
            }
            let lower = line.text().to_lowercase();
            let Some(h) = header.as_ref() else {
                if row_date(line, order).is_some()
                    && line.cells.iter().any(|c| amount(&c.text).is_some())
                {
                    dated_without_header += 1;
                }
                continue;
            };
            if lower.contains("closing balance") || lower.starts_with("total") {
                header = None;
                continue;
            }
            match row_date(line, order) {
                Some((date, printed, at, rest)) => {
                    let mut t = Txn {
                        date,
                        date_printed: printed,
                        description: rest,
                        debit: None,
                        credit: None,
                        balance: None,
                        at: loc.clone(),
                    };
                    for c in line.cells.iter().skip(at + 1) {
                        let found = |v: Decimal| Found {
                            value: v,
                            printed: c.text.clone(),
                            at: cell_loc(&loc, c),
                        };
                        let col = h.col_at(c);
                        if col == Some(Col::Ignore) || col == Some(Col::Date) {
                            continue;
                        }
                        match amount(&c.text).and_then(|a| h.money_col(c).map(|col| (a, col))) {
                            Some(((v, _), Col::Debit)) => t.debit = Some(found(v.abs())),
                            Some(((v, _), Col::Credit)) => t.credit = Some(found(v.abs())),
                            Some(((v, cr), Col::Amount)) => {
                                if v < Decimal::ZERO || cr == Some(false) {
                                    t.debit = Some(found(v.abs()));
                                } else {
                                    t.credit = Some(found(v));
                                }
                            }
                            Some(((v, cr), Col::Balance)) => {
                                t.balance = Some(found(if cr == Some(false) { -v } else { v }));
                            }
                            _ => {
                                if !t.description.is_empty() {
                                    t.description.push(' ');
                                }
                                t.description.push_str(c.text.trim());
                            }
                        }
                    }
                    last_bottom = line.bottom;
                    // A dated line with only a balance (opening, B/F, C/F, closing) moves no
                    // money: it is not a transaction.
                    if t.debit.is_some() || t.credit.is_some() {
                        out.push(t);
                    }
                }
                None => {
                    // A wrapped description line belongs to the transaction above it.
                    let close = line.top - last_bottom < (line.bottom - line.top) * 1.2;
                    let words_only = line.cells.iter().all(|c| amount(&c.text).is_none());
                    if let (true, true, Some(t)) = (close, words_only, out.last_mut()) {
                        if t.at.page == page.page && !lower.contains("balance") {
                            t.description.push(' ');
                            t.description.push_str(&line.text());
                            last_bottom = line.bottom;
                        }
                    }
                }
            }
        }
    }
    if headers == 0 {
        diag.push("no transaction table header recognised".to_owned());
    }
    if dated_without_header > 0 {
        diag.push(format!(
            "{dated_without_header} line(s) start with a date and have an amount, outside any recognised table"
        ));
    }
    out
}

/// Format for messages, grouped the way the document groups (Indian 1,31,218.45 or 131,218.45).
pub fn fmt_amount(d: Decimal, indian: bool) -> String {
    let s = format!("{:.2}", d.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let n = int.len();
    let mut grouped = String::new();
    for (i, ch) in int.chars().enumerate() {
        let left = n - i;
        let mark = if indian {
            left > 3 && (left - 3) % 2 == 0 || left == 3
        } else {
            left % 3 == 0
        };
        if i > 0 && mark {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    format!(
        "{}{grouped}.{frac}",
        if d < Decimal::ZERO { "-" } else { "" }
    )
}

/// Statement arithmetic, done in code (rule 5).
/// One transaction row, as the checks need it.
#[derive(Clone, Debug, Default)]
pub struct CheckRow {
    pub debit: Option<Decimal>,
    pub credit: Option<Decimal>,
    pub balance: Option<Decimal>,
    /// How to name the row in a message, e.g. "03-04-2024 (page 1)".
    pub label: String,
}

/// The statement's values the checks use.
#[derive(Clone, Debug, Default)]
pub struct StatementValues {
    pub opening: Option<Decimal>,
    pub closing: Option<Decimal>,
    pub total_debits: Option<Decimal>,
    pub total_credits: Option<Decimal>,
}

pub(crate) fn statement_checks(facts: &[Fact], txns: &[Txn], indian: bool) -> Vec<Check> {
    let fact = |f: &str| facts.iter().find(|x| x.field == f).and_then(|x| x.value);
    let values = StatementValues {
        opening: fact("opening_balance"),
        closing: fact("closing_balance"),
        total_debits: fact("total_debits"),
        total_credits: fact("total_credits"),
    };
    let rows: Vec<CheckRow> = txns
        .iter()
        .map(|t| CheckRow {
            debit: t.debit.as_ref().map(|f| f.value),
            credit: t.credit.as_ref().map(|f| f.value),
            balance: t.balance.as_ref().map(|f| f.value),
            label: format!("{} (page {})", t.date_printed, t.at.page),
        })
        .collect();
    balance_checks(&values, &rows, indian)
}

/// Arithmetic on a statement, in code: opening + credits − debits = closing, each running
/// balance, and the printed totals against the rows.
pub fn balance_checks(v: &StatementValues, rows: &[CheckRow], indian: bool) -> Vec<Check> {
    let fmt_amount = |d: Decimal| fmt_amount(d, indian);
    let debits: Decimal = rows.iter().filter_map(|t| t.debit).sum();
    let credits: Decimal = rows.iter().filter_map(|t| t.credit).sum();
    let mut out = Vec::new();

    if let (Some(open), Some(close)) = (v.opening, v.closing) {
        if !rows.is_empty() {
            let computed = open + credits - debits;
            out.push(Check {
                name: "balance".into(),
                ok: computed == close,
                detail: if computed == close {
                    format!(
                        "Opening {} + credits {} − debits {} = closing {}",
                        fmt_amount(open),
                        fmt_amount(credits),
                        fmt_amount(debits),
                        fmt_amount(close)
                    )
                } else {
                    format!(
                        "Closing balance doesn't add up: opening {} + credits {} − debits {} = {}, but the statement says {}",
                        fmt_amount(open),
                        fmt_amount(credits),
                        fmt_amount(debits),
                        fmt_amount(computed),
                        fmt_amount(close)
                    )
                },
            });
        }
    }

    let mut prev = v.opening;
    let mut bad = Vec::new();
    let mut checked = 0;
    for t in rows {
        let Some(bal) = t.balance else {
            prev = None;
            continue;
        };
        if let Some(p) = prev {
            checked += 1;
            let delta = t.credit.unwrap_or_default() - t.debit.unwrap_or_default();
            if p + delta != bal {
                bad.push(t.label.clone());
            }
        }
        prev = Some(bal);
    }
    if checked > 0 {
        let shown: Vec<String> = bad.iter().take(5).cloned().collect();
        out.push(Check {
            name: "running-balance".into(),
            ok: bad.is_empty(),
            detail: if bad.is_empty() {
                format!("All {checked} running balances follow from the transactions")
            } else if bad.len() > shown.len() {
                format!(
                    "Running balance breaks at {} and {} more",
                    shown.join(", "),
                    bad.len() - shown.len()
                )
            } else {
                format!("Running balance breaks at {}", shown.join(", "))
            },
        });
    }

    for (printed, sum, label, name) in [
        (v.total_debits, debits, "debits", "total-debits"),
        (v.total_credits, credits, "credits", "total-credits"),
    ] {
        if let Some(printed) = printed {
            out.push(Check {
                name: name.into(),
                ok: printed == sum,
                detail: if printed == sum {
                    format!("Total {label} {} matches the transactions", fmt_amount(sum))
                } else {
                    format!(
                        "Total {label} printed as {} but the transactions add up to {}",
                        fmt_amount(printed),
                        fmt_amount(sum)
                    )
                },
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Forms

fn form_facts(doc: &Doc, t: DocumentType, facts: &mut Vec<Fact>) {
    let labels: &[(&str, &str)] = match t {
        DocumentType::Form16 => &[
            (r"(?i)^gross salary", "gross_salary"),
            (r"(?i)^(total )?tax deducted", "tax_deducted"),
            (r"(?i)^total taxable income", "taxable_income"),
        ],
        DocumentType::Form1099Int => &[
            (r"(?i)^1\s+interest income", "interest_income"),
            (
                r"(?i)^4\s+federal income tax withheld",
                "federal_tax_withheld",
            ),
        ],
        DocumentType::Form1099Div => &[
            (r"(?i)^1a\s+total ordinary dividends", "ordinary_dividends"),
            (r"(?i)^1b\s+qualified dividends", "qualified_dividends"),
            (
                r"(?i)^4\s+federal income tax withheld",
                "federal_tax_withheld",
            ),
        ],
        DocumentType::W2 => &[
            (r"(?i)^1\s+wages", "wages"),
            (
                r"(?i)^2\s+federal income tax withheld",
                "federal_tax_withheld",
            ),
        ],
        DocumentType::T4 => &[
            (r"(?i)^14\s+employment income", "employment_income"),
            (r"(?i)^22\s+income tax deducted", "tax_deducted"),
        ],
        DocumentType::T5 => &[
            (
                r"(?i)^13\s+interest from canadian sources",
                "interest_income",
            ),
            (
                r"(?i)^24\s+actual amount of eligible dividends",
                "eligible_dividends",
            ),
        ],
        _ => &[],
    };
    let compiled: Vec<(Regex, &str)> = labels
        .iter()
        .filter_map(|(re, f)| Regex::new(re).ok().map(|r| (r, *f)))
        .collect();
    for (loc, line) in doc.lines() {
        let Some(first) = line.cells.first() else {
            continue;
        };
        for (re, field) in &compiled {
            if facts.iter().any(|f| f.field == *field) || !re.is_match(&first.text) {
                continue;
            }
            if let Some((f, _)) = last_amount(line, &loc) {
                facts.push(Fact {
                    date: None,
                    field: (*field).to_owned(),
                    printed: f.printed,
                    value: Some(f.value),
                    at: f.at,
                });
            }
        }
    }
    static TAN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\bTAN\b[^:]*:\s*([A-Z]{4}\d{5}[A-Z])").expect("regex"));
    if t == DocumentType::Form16 {
        for (loc, line) in doc.lines() {
            for c in &line.cells {
                if let Some(m) = TAN.captures(&c.text) {
                    facts.push(Fact {
                        date: None,
                        field: "deductor_tan".into(),
                        printed: m[1].to_owned(),
                        value: None,
                        at: cell_loc(&loc, c),
                    });
                }
            }
        }
    }
}

/// Human label for a fact field.
pub fn field_label(field: &str) -> String {
    match field {
        "institution" => "Institution".to_owned(),
        "account_last4" => "Account".to_owned(),
        "period" => "Period".to_owned(),
        "doc_type" => "Document type".to_owned(),
        "jurisdiction" => "Country".to_owned(),
        f => crate::schema::label_of(f),
    }
}

/// Months (first day of each) from `from` to `to`, inclusive.
pub fn months_between(from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
    let mut out = Vec::new();
    let mut d = NaiveDate::from_ymd_opt(from.year(), from.month(), 1);
    while let Some(m) = d {
        if m > to {
            break;
        }
        out.push(m);
        d = if m.month() == 12 {
            NaiveDate::from_ymd_opt(m.year() + 1, 1, 1)
        } else {
            NaiveDate::from_ymd_opt(m.year(), m.month() + 1, 1)
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(top: f32, cells: &[(f32, f32, &str)]) -> Line {
        Line {
            top,
            bottom: top + 10.0,
            cells: cells
                .iter()
                .map(|(x0, x1, t)| Cell {
                    x0: *x0,
                    x1: *x1,
                    text: (*t).to_owned(),
                })
                .collect(),
        }
    }

    #[test]
    fn header_words_not_exact_strings() {
        assert_eq!(header_role("Withdrawal Amt (Rs.)"), Some(Col::Debit));
        assert_eq!(header_role("Deposit Amt."), Some(Col::Credit));
        assert_eq!(header_role("Balance (INR)"), Some(Col::Balance));
        assert_eq!(header_role("Txn Date"), Some(Col::Date));
        assert_eq!(header_role("Value Date"), Some(Col::Ignore));
        assert_eq!(header_role("Chq./Ref.No."), Some(Col::Ignore));
        assert_eq!(header_role("Amount in INR"), Some(Col::Amount));
        assert_eq!(header_role("Amount Dr/Cr"), Some(Col::Amount));
        assert_eq!(header_role("Paid in"), Some(Col::Credit));
        assert_eq!(header_role("Narration"), Some(Col::Description));
        assert_eq!(
            header_role("The balance shown here includes all pending transactions"),
            None
        );
    }

    #[test]
    fn ifsc_names_the_bank_only_next_to_its_label() {
        let pages = vec![PageText {
            page: 1,
            width: 600.0,
            height: 800.0,
            lines: vec![
                line(100.0, &[(10.0, 200.0, "NEFT/HDFC0001234/someone")]),
                line(
                    120.0,
                    &[(10.0, 60.0, "IFSC Code"), (100.0, 200.0, "IOBA0001234")],
                ),
            ],
        }];
        let doc = Doc::new(&pages);
        let f = ifsc_institution(&doc).unwrap();
        assert_eq!(f.value, "Indian Overseas Bank");
        assert_eq!(f.printed, "IFSC IOBA0001234");
        assert_eq!(f.at.line, 1);
    }

    #[test]
    fn amount_inside_a_label_cell() {
        let (v, cr, _) = amount_in_text("Opening Balance : \u{20b9} 12,345.00 Cr").unwrap();
        assert_eq!(v.to_string(), "12345.00");
        assert_eq!(cr, Some(true));
        assert!(amount_in_text("Opening balance as on 01.04.2025").is_none());
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn dates() {
        use DateOrder::*;
        assert_eq!(parse_date("05-04-2024", DayFirst), Some(d(2024, 4, 5)));
        assert_eq!(parse_date("05-04-2024", MonthFirst), Some(d(2024, 5, 4)));
        assert_eq!(parse_date("05-04-2024", Unknown), None);
        assert_eq!(parse_date("13/04/2024", Unknown), Some(d(2024, 4, 13)));
        assert_eq!(parse_date("01-Apr-2024", Unknown), Some(d(2024, 4, 1)));
        assert_eq!(parse_date("Apr 30, 2024", Unknown), Some(d(2024, 4, 30)));
        assert_eq!(parse_date("2024-04-30", Unknown), Some(d(2024, 4, 30)));
        assert_eq!(parse_date("31 March 2025", Unknown), Some(d(2025, 3, 31)));
        assert_eq!(parse_date("30-02-2024", DayFirst), None);
    }

    #[test]
    fn amounts_need_money_shape() {
        assert_eq!(
            amount("1,250.00").map(|a| a.0.to_string()),
            Some("1250.00".into())
        );
        assert_eq!(
            amount("1,31,218.45").map(|a| a.0.to_string()),
            Some("131218.45".into())
        );
        assert_eq!(amount("12,345.00 Cr").map(|a| a.1), Some(Some(true)));
        assert_eq!(
            amount("$1,234.56").map(|a| a.0.to_string()),
            Some("1234.56".into())
        );
        assert!(amount("2024").is_none());
        assert!(amount("Rent").is_none());
    }

    #[test]
    fn word_edges() {
        assert!(contains_word("form t4 slip", "t4"));
        assert!(!contains_word("route t40", "t4"));
        assert!(contains_word("1099-int", "1099-int"));
    }

    #[test]
    fn grouping_for_messages() {
        assert_eq!(fmt_amount(Decimal::new(13121845, 2), false), "131,218.45");
        assert_eq!(fmt_amount(Decimal::new(13121845, 2), true), "1,31,218.45");
        assert_eq!(fmt_amount(Decimal::new(102000000, 2), true), "10,20,000.00");
        assert_eq!(fmt_amount(Decimal::new(99900, 2), true), "999.00");
        assert_eq!(fmt_amount(Decimal::new(-5, 1), false), "-0.50");
    }
}
