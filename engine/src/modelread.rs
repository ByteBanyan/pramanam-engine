//! Reading with a model, for layouts the rules do not know and for scans.
//!
//! The model sees each page as an image together with the page's text (its text layer, or
//! Vision OCR for scans) and copies values into JSON shaped by the document type's schema. It
//! does not compute anything. Code then:
//! - keeps a number or date only if it is found in the page text (with its line and position),
//!   so nothing the model made up can enter the vault;
//! - parses amounts and dates, works out the account's last four digits, and checks the
//!   arithmetic (opening + credits − debits = closing, running balances, printed totals).
//!
//! Values the rules already read with their positions stay as they are; the model fills gaps.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};

use regex::Regex;
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};

use crate::amount::{Amount, Currency};
use crate::meta::{DocMeta, Labelled, Person, Table};
use crate::model::{DocumentType, Kind};
use crate::pack::Packs;
use crate::pdf::PageText;
use crate::read::{self, Confidence, DateOrder, Fact, Found, Loc, Reading, Txn};
use crate::schema::FieldKind;
use crate::taxyear::Jurisdiction;

/// Version of the prompt and schema below, recorded in provenance.
pub const PROMPT_VERSION: &str = "pramanam-prompt 13";

/// The system prompt.
pub fn instructions(t: impl Into<Kind>, packs: &Packs) -> String {
    let t = t.into();
    let s = packs.schema(t);
    let fields: Vec<String> = s
        .fields
        .iter()
        .map(|f| format!("   - {}: {}", f.id, f.label))
        .collect();
    let types: Vec<String> = packs
        .types_for(t.country)
        .iter()
        .chain([&DocumentType::Other])
        .map(|d| {
            match packs
                .type_def((*d, t.country))
                .and_then(|t| t.about.as_deref())
            {
                Some(about) => format!("{} ({}: {about})", d.as_str(), d.label()),
                None => format!("{} ({})", d.as_str(), d.label()),
            }
        })
        .collect();
    let mut out = format!(
        "You copy values from one page of a personal document into JSON. You are given \
the page as an image and the text printed on it (one printed line per line, cells separated by \
\" | \").

Rules:
1. Copy every value exactly as printed: the same digits, commas, decimal point, signs and date \
format. Do not reformat, convert, round or translate anything.
2. Never calculate, add up, infer or guess. If a value is not printed on this page, give null. A \
total or a balance that is not printed is null.
3. Take the exact characters from the text; use the image to see the layout: which column a \
number sits in and which lines belong to one row.
4. document_type: what this document is, one of: {}. Use \"other\" if none fits.
5. institution: the bank, employer or company that issued the document, as printed or as shown \
in its logo. Never the customer's name.
6. account_number: the customer's account or card number as printed, masks included (for \
example XXXX1234). Not an IFSC, branch code, customer ID or reference number.
7. period_from and period_to: the first and last day the document covers (statement period, \
financial or tax year), as printed. Null if not printed.
8. currency: the ISO 4217 code (INR, USD, CAD, ...) only if the page shows it by symbol, code or \
name; otherwise null.
9. values: these amounts, as printed, only where the page prints them next to a label that names \
them: a totals line, a summary box, an opening or closing balance line. In a summary, the line \
for all money in (deposits, credits, additions) is total_credits and the line for all money out \
(withdrawals, debits, subtractions, payments) is total_debits, with or without the word
\"total\". If the page prints no such line, the value is null: never add up rows to make one.
{}",
        types.join("; "),
        if fields.is_empty() {
            "   (none for this kind of document)".to_owned()
        } else {
            fields.join("\n")
        }
    );
    if s.table.is_some() {
        out.push_str(
            "
10. transactions: every transaction row on this page, top to bottom. They may be in one table or \
in separate sections (deposits, withdrawals, checks, fees): include the rows of every section. \
date: the transaction (posting) date as printed, even without a year; not the value date. \
description: the row's narration; join it when it wraps onto several lines. amount: the money \
the row moves, as printed, without any Dr/Cr mark. direction: \"in\" for money coming in \
(deposit, credit, Cr, addition), \"out\" for money going out (withdrawal, debit, Dr, payment, \
cheque, fee); when a section or column holds a single amount, its heading tells the direction. \
balance: the running balance printed on the row, with any Cr or Dr mark, or null. Leave out \
opening balance, closing balance, brought/carried forward and total lines: they are not \
transactions. If the page has no transactions, give an empty list.",
        );
    }
    let mut n = if s.table.is_some() { 11 } else { 10 };
    let mut rule = |text: &str| {
        out.push_str(&format!("\n{n}. {text}"));
        n += 1;
    };
    rule(
        "kind: what this document is, in a few plain words as a person would say it (for example \
\"savings account statement\", \"salary certificate\", \"electricity bill\").",
    );
    rule("document_date: the date the document was issued or generated, as printed, or null.");
    let spec = read_spec(t, packs);
    let wants = |name: &str| {
        spec.shared
            .as_ref()
            .is_none_or(|v| v.iter().any(|x| x == name))
    };
    if !spec.page_kinds.is_empty() {
        let kinds: Vec<String> = spec
            .page_kinds
            .iter()
            .map(|k| format!("\"{}\" ({})", k.id, k.about))
            .collect();
        rule(&format!(
            "page_kind: what this page is, one of: {}. Fill only what this kind of page holds; \
leave the rest null or empty.",
            kinds.join("; ")
        ));
        if !spec.values_from.is_empty() {
            rule(&format!(
                "values: only on a page of kind {}; on any other page every value is null.",
                spec.values_from.join(" or ")
            ));
        }
    }
    for l in &spec.lists {
        let cols: Vec<String> = l
            .columns
            .iter()
            .map(|c| {
                let mut d = format!("{}: {}", c.id, c.label);
                if let Some(a) = &c.about {
                    d.push_str(&format!(", {a}"));
                }
                if !c.choices.is_empty() {
                    d.push_str(&format!(" (one of: {})", c.choices.join(", ")));
                }
                d
            })
            .collect();
        rule(&format!(
            "{}: {} One entry per item, each once; several may share one page. Each has {}. An \
empty list if the page has none.",
            l.id,
            l.about,
            cols.join("; ")
        ));
    }
    if wants("people") {
        rule(
            "people: every person named on this page, with their role as printed or as shown by \
the page (account holder, employee, nominee, ...), or null. Not companies.",
        );
    }
    if wants("references") {
        rule(
            "references: identifying numbers printed next to their own short printed label (account, \
card, customer ID, CIF, IFSC, MICR, PAN, TAN, policy, folio, invoice, reference). label and value \
exactly as printed. Only a real label/value pair: not a heading, title, instruction, box \
explanation, form name, footnote, watermark or summary. The value must be different from the label.",
        );
    }
    if wants("fields") {
        rule(
            "fields: every other value printed next to its own short printed label on this page (for \
example Branch, Interest rate, Nominee, Address), as label and value exactly as printed. Only a \
real label/value pair: not a heading, title, instruction, box explanation, form name, footnote, \
watermark, summary or table row. The value must be different from the label. Leave it out when \
there is no printed label/value pair.",
        );
    }
    if s.table.is_none() && wants("tables") {
        rule(
            "tables: every table on this page: its title if printed, its column headings, and \
its rows cell by cell, exactly as printed. An empty list if there is none.",
        );
    }
    rule(
        "summary: one plain sentence saying what this page is about, using only what is printed. \
Never calculate.",
    );
    rule(
        "Give each person, reference, field and row once. Never repeat an entry: when everything \
printed on the page is listed, end the list.",
    );
    if let Some(d) = packs.type_def(t) {
        if let Some(notes) = &d.notes {
            out.push_str(&format!("\n\nAbout a {}: {notes}", d.label));
        }
    }
    out
}

/// How the pack reads `t` (its `read:` block), or the default: every shared list.
fn read_spec(t: Kind, packs: &Packs) -> crate::pack::ReadSpec {
    packs
        .type_def(t)
        .map(|d| d.read.clone())
        .unwrap_or_default()
}

/// Keep each of the type's own lists in `json` as a table titled as the pack says (columns by
/// their labels), so whatever reads tables finds them.
pub fn fold_lists(json: &mut Value, t: impl Into<Kind>, packs: &Packs) {
    let spec = read_spec(t.into(), packs);
    for l in &spec.lists {
        let rows: Vec<Value> = json[l.id.as_str()]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                Value::Array(
                    l.columns
                        .iter()
                        .map(|c| json!(r[c.id.as_str()].as_str().unwrap_or_default()))
                        .collect(),
                )
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        let table = json!({
            "title": l.title,
            "columns": l.columns.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
            "rows": rows,
        });
        if !json["tables"].is_array() {
            json["tables"] = json!([]);
        }
        if let Some(tables) = json["tables"].as_array_mut() {
            tables.push(table);
        }
    }
}

/// What the first, short call says about a document: its country, and its type if a pack knows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recognised {
    pub doc_type: Option<DocumentType>,
    pub country: Country,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Country {
    Is(Jurisdiction),
    /// A country Pramanam has no calendar for.
    Elsewhere,
    /// The page does not show it.
    Unknown,
}

const COUNTRIES: [Jurisdiction; 3] = [
    Jurisdiction::India,
    Jurisdiction::UnitedStates,
    Jurisdiction::Canada,
];

/// The prompt for the first, short call: which country is this document from, and what kind is
/// it? (The page follows, as for reading.) Asked whatever packs are on: a file is never taken
/// to be from the country of a pack the user happens to have.
pub fn recognise_instructions(packs: &Packs) -> String {
    let line = |d: &crate::pack::TypeDef| match &d.about {
        Some(about) => format!("- {}: {}. {about}\n", d.id, d.label),
        None => format!("- {}: {}\n", d.id, d.label),
    };
    let mut kinds = String::new();
    // Kinds every country has are listed once; the country is a question of its own.
    kinds.push_str("\nKinds from any country:\n");
    for t in packs.known_types() {
        if let Some(d) = packs.type_def(t).filter(|d| d.any_country) {
            kinds.push_str(&line(d));
        }
    }
    for p in packs.all() {
        let from = p.country().map_or("any country", |j| j.label());
        kinds.push_str(&format!("\nKinds only from {from}:\n"));
        for d in p.types.iter().filter(|d| !d.any_country) {
            kinds.push_str(&line(d));
        }
    }
    let countries: Vec<String> = COUNTRIES
        .iter()
        .map(|j| format!("\"{}\" ({})", j.as_str(), j.label()))
        .collect();
    format!(
        "You say where a personal document is from and what kind it is. You are given one page as \
an image and the text printed on it.
country: the country whose bank, employer, broker or authority issued it: {}, \"other\" for any \
other country. Judge by the issuer, its address, the form's name, the bank codes and the tax \
authority; the customer's own address or a foreign currency alone does not decide it. \"unknown\" \
if the page does not show it.
document_type: one of the kinds below; \"other\" if none fits. A form that prints its own name or \
number (\"Form W-2\", \"T4\", \"Form 16\") is that form. Otherwise choose from the any-country list or \
that country's own list.
{kinds}",
        countries.join(", ")
    )
}

/// The answer to [`recognise_instructions`]: one country and one kind, nothing else.
pub fn recognise_schema(packs: &Packs) -> Value {
    let types: Vec<&str> = packs
        .known_types()
        .iter()
        .chain([&DocumentType::Other])
        .map(DocumentType::as_str)
        .collect();
    let countries: Vec<&str> = COUNTRIES
        .iter()
        .map(|j| j.as_str())
        .chain(["other", "unknown"])
        .collect();
    json!({
        "type": "object",
        "properties": {
            "country": {"type": "string", "enum": countries},
            "document_type": {"type": "string", "enum": types},
        },
        "required": ["country", "document_type"],
        "additionalProperties": false,
    })
}

/// Lines from the top of the first page in which a form's title is looked for.
const TITLE_LINES: usize = 15;

/// The official form whose own title heads the first page ("Form 1099-B", "T4 Statement of
/// Remuneration Paid"), from the titles the packs give. The title must start a cell (a year may
/// come before it) and not run on as a sentence ("Form 1099-B will be mailed in February").
/// `None` when no form's title is there, or those of two forms are.
pub fn titled(pages: &[PageText], packs: &Packs) -> Option<DocumentType> {
    static YEAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:19|20)\d\d\s+").expect("regex"));
    let page = pages.iter().find(|p| !p.lines.is_empty())?;
    let cells: Vec<&str> = page
        .lines
        .iter()
        .take(TITLE_LINES)
        .flat_map(|l| &l.cells)
        .map(|c| {
            let t = c.text.trim();
            YEAR.find(t).map_or(t, |m| &t[m.end()..])
        })
        .collect();
    let heads = |title: &str| {
        cells.iter().any(|c| {
            let (Some(start), Some(rest)) = (c.get(..title.len()), c.get(title.len()..)) else {
                return false;
            };
            let glued = rest.starts_with(|x: char| x.is_alphanumeric() || x == '-');
            let sentence = rest.trim_start().starts_with(char::is_lowercase);
            start.eq_ignore_ascii_case(title) && !glued && !sentence
        })
    };
    // An official form's name says more than "Brokerage statement" on the same page.
    [false, true].into_iter().find_map(|any_country| {
        let found: Vec<DocumentType> = packs
            .all()
            .iter()
            .flat_map(|p| &p.types)
            .filter(|d| d.any_country == any_country && d.titles.iter().any(|t| heads(t)))
            .map(|d| DocumentType::from_id(&d.id))
            .collect();
        let first = *found.first()?;
        Some(found.iter().all(|t| *t == first).then_some(first))
    })?
}

/// `text` begins with `name` as a whole ("Chase Bank" but not "Chase Bankers"), in any case.
fn begins_with(text: &str, name: &str) -> bool {
    let (Some(start), Some(rest)) = (text.get(..name.len()), text.get(name.len()..)) else {
        return false;
    };
    start.eq_ignore_ascii_case(name) && !rest.starts_with(char::is_alphanumeric)
}

/// The country of the institution named at the start of `text`, from the packs' lists. The longest
/// name wins: "ICICI Bank Canada" is Canadian, "ICICI Bank" Indian.
pub fn institution_country(text: &str, packs: &Packs) -> Option<Jurisdiction> {
    let text = text.trim();
    let text = if begins_with(text, "the") {
        text[3..].trim_start()
    } else {
        text
    };
    packs
        .all()
        .iter()
        .flat_map(|p| p.institutions.iter().map(move |n| (n, p.country())))
        .filter(|(n, _)| begins_with(text, n))
        .max_by_key(|(n, _)| n.len())?
        .1
}

/// The institution's name as the model read it, from the first page that gives one.
pub fn institution_read(answers: &[PageAnswer]) -> Option<String> {
    answers
        .iter()
        .filter_map(|a| a.json["institution"].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The country of the listed institution that heads the first page or signs its foot. Rows that
/// start with a date are not looked at: a payment to a bank is not its letterhead. `None` when
/// no listed name is there, or those of two countries are.
pub fn listed_country(pages: &[PageText], packs: &Packs) -> Option<Jurisdiction> {
    static ROW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(\d|(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+\d)")
            .expect("regex")
    });
    let page = pages.iter().find(|p| !p.lines.is_empty())?;
    let look = |lines: &[crate::pdf::Line]| -> Vec<Jurisdiction> {
        let mut out: Vec<Jurisdiction> = Vec::new();
        for l in lines.iter().filter(|l| !ROW.is_match(&l.text())) {
            for j in l
                .cells
                .iter()
                .filter_map(|c| institution_country(&c.text, packs))
            {
                if !out.contains(&j) {
                    out.push(j);
                }
            }
        }
        out
    };
    let (head, rest) = page.lines.split_at(page.lines.len().min(TITLE_LINES));
    let mut found = look(head);
    if found.is_empty() {
        found = look(&rest[rest.len().saturating_sub(TITLE_LINES)..]);
    }
    match found.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// What a recognise answer says.
pub fn recognised(answer: &Value, packs: &Packs) -> Recognised {
    Recognised {
        doc_type: answer["document_type"]
            .as_str()
            .map(DocumentType::from_id)
            .filter(|t| *t != DocumentType::Other && packs.knows(*t)),
        country: match answer["country"].as_str() {
            Some("other") => Country::Elsewhere,
            Some(s) => Jurisdiction::from_id(s).map_or(Country::Unknown, Country::Is),
            None => Country::Unknown,
        },
    }
}

/// The country a document is from: the one its type belongs to (a W-2 is American), else the one
/// its page proves (`mark`: "Member of CDIC", or an institution the packs list), else what the
/// model said, else what the page's other words point to (`page`).
pub fn country_of(
    t: DocumentType,
    mark: Option<Jurisdiction>,
    said: Country,
    page: Option<Jurisdiction>,
) -> Option<Jurisdiction> {
    t.jurisdiction().or(mark).or(match said {
        Country::Is(j) => Some(j),
        Country::Elsewhere => None,
        Country::Unknown => page,
    })
}

/// Ceilings on the lists one page's answer may hold: far above what a page prints (a dense
/// statement page has about 60 rows), low enough that a model caught repeating itself stops.
const MAX_PEOPLE: usize = 12;
const MAX_REFERENCES: usize = 24;
const MAX_FIELDS: usize = 40;
const MAX_TABLES: usize = 8;
const MAX_COLUMNS: usize = 16;
const MAX_ROWS: usize = 150;

/// The JSON schema the model's answer must match (llama.cpp turns it into a grammar).
pub fn json_schema(t: impl Into<Kind>, packs: &Packs) -> Value {
    let t = t.into();
    let s = packs.schema(t);
    let text = || json!({"type": ["string", "null"]});
    let mut values = Map::new();
    for f in &s.fields {
        values.insert(f.id.to_owned(), text());
    }
    let types: Vec<&str> = packs
        .types_for(t.country)
        .iter()
        .chain([&DocumentType::Other])
        .map(DocumentType::as_str)
        .collect();
    let mut props = json!({
        "document_type": {"type": "string", "enum": types},
        "institution": text(),
        "account_number": text(),
        "period_from": text(),
        "period_to": text(),
        "currency": text(),
        "values": {
            "type": "object",
            "properties": values,
            "required": s.fields.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
            "additionalProperties": false,
        },
    });
    let mut required = vec![
        "document_type",
        "institution",
        "account_number",
        "period_from",
        "period_to",
        "currency",
        "values",
    ];
    // Every list has a ceiling far above what one page prints, so a model that starts repeating
    // an entry is stopped by the grammar instead of writing until the length limit.
    let pairs = |a: &str, b: &str, b_null: bool, max: usize| {
        json!({
            "type": "array",
            "maxItems": max,
            "items": {
                "type": "object",
                "properties": {
                    a: {"type": "string"},
                    b: if b_null { json!({"type": ["string", "null"]}) } else { json!({"type": "string"}) },
                },
                "required": [a, b],
                "additionalProperties": false,
            },
        })
    };
    let spec = read_spec(t, packs);
    let wants = |name: &str| {
        spec.shared
            .as_ref()
            .is_none_or(|v| v.iter().any(|x| x == name))
    };
    props["kind"] = text();
    props["document_date"] = text();
    props["summary"] = text();
    required.extend(["kind", "document_date", "summary"]);
    for (key, a, b, null, max) in [
        ("people", "name", "role", true, MAX_PEOPLE),
        ("references", "label", "value", false, MAX_REFERENCES),
        ("fields", "label", "value", false, MAX_FIELDS),
    ] {
        if wants(key) {
            props[key] = pairs(a, b, null, max);
            required.push(key);
        }
    }
    if !spec.page_kinds.is_empty() {
        let kinds: Vec<&str> = spec.page_kinds.iter().map(|k| k.id.as_str()).collect();
        props["page_kind"] = json!({"type": "string", "enum": kinds});
        required.push("page_kind");
    }
    let mut own: Vec<String> = Vec::new();
    for l in &spec.lists {
        let mut cols = Map::new();
        for c in &l.columns {
            cols.insert(
                c.id.clone(),
                if c.choices.is_empty() {
                    json!({"type": "string"})
                } else {
                    json!({"type": "string", "enum": c.choices})
                },
            );
        }
        props[l.id.as_str()] = json!({
            "type": "array",
            "maxItems": l.max,
            "items": {
                "type": "object",
                "properties": cols,
                "required": l.columns.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                "additionalProperties": false,
            },
        });
        own.push(l.id.clone());
    }
    let mut required: Vec<&str> = required;
    required.extend(own.iter().map(String::as_str));
    if s.table.is_none() && wants("tables") {
        props["tables"] = json!({
            "type": "array",
            "maxItems": MAX_TABLES,
            "items": {
                "type": "object",
                "properties": {
                    "title": text(),
                    "columns": {"type": "array", "maxItems": MAX_COLUMNS, "items": {"type": "string"}},
                    "rows": {
                        "type": "array",
                        "maxItems": MAX_ROWS,
                        "items": {"type": "array", "maxItems": MAX_COLUMNS, "items": {"type": "string"}},
                    },
                },
                "required": ["title", "columns", "rows"],
                "additionalProperties": false,
            },
        });
        required.push("tables");
    }
    if s.table.is_some() {
        props["transactions"] = json!({
            "type": "array",
            "maxItems": MAX_ROWS,
            "items": {
                "type": "object",
                "properties": {
                    "date": {"type": "string"},
                    "description": {"type": "string"},
                    "amount": {"type": "string"},
                    "direction": {"type": "string", "enum": ["in", "out"]},
                    "balance": text(),
                },
                "required": ["date", "description", "amount", "direction", "balance"],
                "additionalProperties": false,
            },
        });
        required.push("transactions");
    }
    json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": false,
    })
}

/// What the document says, from every page's answer: the kind and summary from the first page
/// that gives them, the rest gathered page by page without repeats.
pub fn metadata(answers: &[PageAnswer]) -> DocMeta {
    let s = |v: &Value| {
        v.as_str()
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
    };
    let first = |key: &str| answers.iter().find_map(|a| s(&a.json[key]));
    let mut m = DocMeta {
        kind: first("kind"),
        summary: first("summary"),
        document_date: first("document_date"),
        ..DocMeta::default()
    };
    let items = |a: &PageAnswer, key: &str| -> Vec<(String, Option<String>)> {
        a.json[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| {
                let (k, v) = match key {
                    "people" => ("name", "role"),
                    _ => ("label", "value"),
                };
                let (label, value) = (s(&x[k])?, s(&x[v]));
                let kept = key == "people" || is_pair(&label, value.as_deref()?);
                kept.then_some((label, value))
            })
            .collect()
    };
    for a in answers {
        for (name, role) in items(a, "people") {
            if !m.people.iter().any(|p| p.name == name) {
                m.people.push(Person {
                    name,
                    role,
                    page: a.page,
                });
            }
        }
        for (key, out) in [("references", &mut m.references), ("fields", &mut m.fields)] {
            for (label, value) in items(a, key) {
                let Some(value) = value else { continue };
                if !out.iter().any(|x| x.label == label && x.value == value) {
                    out.push(Labelled {
                        label,
                        value,
                        page: a.page,
                    });
                }
            }
        }
        for t in a.json["tables"].as_array().into_iter().flatten() {
            let cells = |v: &Value| -> Vec<String> {
                v.as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| c.as_str().unwrap_or_default().trim().to_owned())
                    .collect()
            };
            let rows: Vec<Vec<String>> = t["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(cells)
                .filter(|r| r.iter().any(|c| !c.is_empty()))
                .collect();
            if !rows.is_empty() {
                m.tables.push(Table {
                    page: a.page,
                    title: s(&t["title"]),
                    columns: cells(&t["columns"]),
                    rows,
                });
            }
        }
    }
    m
}

/// The page text as the model sees it.
pub fn page_prompt(page: &PageText, of: usize) -> String {
    let lines: Vec<String> = page
        .lines
        .iter()
        .map(|l| {
            l.cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    format!(
        "Page {} of {of}. Text on this page:\n{}",
        page.page,
        lines.join("\n")
    )
}

/// What the model gave for one page.
#[derive(Clone, Debug)]
pub struct PageAnswer {
    pub page: u32,
    pub json: Value,
}

/// The document type the model saw, from the first page that names one other than `other`.
pub fn answered_type(answers: &[PageAnswer], packs: &Packs) -> Option<DocumentType> {
    answers
        .iter()
        .filter_map(|a| a.json["document_type"].as_str())
        .map(DocumentType::from_id)
        .find(|t| *t != DocumentType::Other && packs.knows(*t))
}

/// The first number in `text` (a year, an amount, a date) that the pages do not print.
fn unprinted_number(text: &str, pages: &[PageText]) -> Option<String> {
    static NUM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d[\d,./-]*\d|\d").expect("valid pattern"));
    let printed: String = all_lines(pages)
        .map(|(_, l)| read::compact(&l))
        .collect::<Vec<_>>()
        .join(" ");
    NUM.find_iter(text)
        .map(|m| m.as_str().trim_end_matches(['.', ',', '-', '/']).to_owned())
        .find(|n| !printed.contains(&read::compact(n)))
}

/// The type the model gave for the first page it read, if a pack knows it.
pub fn first_page_type(answers: &[PageAnswer], packs: &Packs) -> Option<DocumentType> {
    answers
        .first()
        .and_then(|a| a.json["document_type"].as_str())
        .map(DocumentType::from_id)
        .filter(|t| *t != DocumentType::Other && packs.knows(*t))
}

/// What the pages say about the one year a document covers.
pub enum NamedYear {
    /// One year: the only one named, or the one the model read among those named.
    Found(Found<(NaiveDate, NaiveDate)>),
    /// Several years are named and nothing says which one the document is about.
    Several(Vec<String>),
    None,
}

/// What the model gave as the period or as a value labelled with a year ("2026-27",
/// "01-04-2026", "Tax Year 2026-27"): hints to pick among the years the pages name.
pub fn year_hints(answers: &[PageAnswer]) -> Vec<String> {
    let mut out = Vec::new();
    for a in answers {
        for k in ["period_from", "period_to"] {
            if let Some(s) = a.json[k].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.push(s.to_owned());
            }
        }
        for f in a.json["fields"].as_array().into_iter().flatten() {
            let label = f["label"].as_str().unwrap_or("").to_lowercase();
            if label.contains("year") || label.contains("period") {
                if let Some(v) = f["value"].as_str() {
                    out.push(format!("{} {v}", f["label"].as_str().unwrap_or("")));
                    out.push(v.to_owned());
                }
            }
        }
    }
    out
}

/// For a type that covers a whole year and may only name it: the years the pages name in the
/// pack's words. With one, that year; with several, the one the model's `hints` point to, if
/// they point to exactly one of them; otherwise the user decides. A year nothing on the page
/// names is never used.
pub fn year_by_name(
    pages: &[PageText],
    packs: &Packs,
    t: impl Into<Kind>,
    hints: &[String],
) -> NamedYear {
    let t = t.into();
    if !packs.type_def(t).is_some_and(|d| d.year_by_name) {
        return NamedYear::None;
    }
    let Some(j) = t.country else {
        return NamedYear::None;
    };
    let mut named: Vec<(crate::taxyear::TaxYear, String, Loc)> = Vec::new();
    let look = |named: &mut Vec<(crate::taxyear::TaxYear, String, Loc)>, at: &Loc, text: &str| {
        for (y, printed) in packs.years_named(j, text) {
            if !named.iter().any(|(x, _, _)| *x == y) {
                named.push((y, printed, at.clone()));
            }
        }
    };
    let lines: Vec<(Loc, String)> = all_lines(pages).collect();
    for (at, line) in &lines {
        look(&mut named, at, line);
    }
    // A form may print the year in a box under its words: then two lines name it together.
    if named.is_empty() {
        for two in lines.windows(2).filter(|w| w[0].0.page == w[1].0.page) {
            look(&mut named, &two[0].0, &format!("{} {}", two[0].1, two[1].1));
        }
    }
    let found = |(y, printed, at): (crate::taxyear::TaxYear, String, Loc)| {
        NamedYear::Found(Found {
            value: y.bounds(),
            printed,
            at,
        })
    };
    match named.len() {
        0 => return NamedYear::None,
        1 => return found(named.remove(0)),
        _ => {}
    }
    let mut pointed: Vec<crate::taxyear::TaxYear> = Vec::new();
    for h in hints {
        let mut ys: Vec<crate::taxyear::TaxYear> = packs
            .years_named(j, h)
            .into_iter()
            .map(|(y, _)| y)
            .collect();
        ys.extend(packs.year_of_range(j, h));
        for order in [DateOrder::DayFirst, DateOrder::MonthFirst] {
            if let Some(d) = read::parse_date(h, order) {
                ys.push(crate::taxyear::TaxYear::containing(j, d));
            }
        }
        for y in ys {
            if named.iter().any(|(x, _, _)| *x == y) && !pointed.contains(&y) {
                pointed.push(y);
            }
        }
    }
    if let [y] = pointed.as_slice() {
        let i = named
            .iter()
            .position(|(x, _, _)| x == y)
            .expect("pointed years are named");
        return found(named.remove(i));
    }
    NamedYear::Several(named.into_iter().map(|(_, p, _)| p).collect())
}

/// Combine the rules' reading with the model's answers. `engine` names the model, for the
/// reasons shown to the user.
pub fn merge(
    pages: &[PageText],
    answers: &[PageAnswer],
    base: &Reading,
    user_type: Option<DocumentType>,
    engine: &str,
    strict: bool,
    packs: &Packs,
) -> (Reading, Vec<String>) {
    let mut r = base.clone();
    let mut model_fields: Vec<String> = Vec::new();
    let mut diag: Vec<String> = Vec::new();

    if user_type.is_none() && r.doc_type == DocumentType::Other {
        if let Some(t) = answered_type(answers, packs) {
            r.doc_type = t;
            r.reasons
                .push(format!("{engine} read it as a {}", t.label()));
            model_fields.push("doc_type".to_owned());
        }
    }
    if r.jurisdiction.is_none() {
        r.jurisdiction = r.doc_type.jurisdiction();
    }
    let first_str = |key: &str| -> Option<(u32, String)> {
        answers.iter().find_map(|a| {
            a.json[key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| (a.page, s.to_owned()))
        })
    };
    if r.currency.is_none() {
        r.currency = first_str("currency")
            .and_then(|(_, c)| c.to_uppercase().parse::<Currency>().ok())
            .or_else(|| read::currency_in(pages, r.jurisdiction));
    }
    let order = read::date_order_of(pages, r.jurisdiction);
    r.meta = metadata(answers);
    // The summary is the model's own sentence: keep it only if every number in it is printed
    // on the page (a year or an amount it made up would read as a fact).
    if let Some(s) = &r.meta.summary {
        if let Some(n) = unprinted_number(s, pages) {
            diag.push(format!(
                "summary: \"{n}\" is not printed on the page; left out"
            ));
            r.meta.summary = None;
        }
    }
    r.meta.issued = r
        .meta
        .document_date
        .as_deref()
        .and_then(|d| read::parse_date(d, order));
    // Only how amounts are printed, not whose money it is: Canada also writes "1 234,56 $".
    let style = match r.jurisdiction {
        Some(Jurisdiction::Canada) => "CAD",
        _ => "XXX",
    };
    let any = || -> Currency { style.parse().expect("currency code") };

    // Institution: printed text if found; otherwise the model read it from the image (a logo).
    if r.institution.is_none() {
        if let Some((page, name)) = first_str("institution") {
            let at = find_text(pages, &name);
            let from_image = at.is_none();
            r.institution = Some(Found {
                value: name.clone(),
                printed: name,
                at: at.unwrap_or_else(|| page_loc(pages, page)),
            });
            model_fields.push("institution".to_owned());
            if from_image {
                r.reasons.push(format!(
                    "Institution name read from the page image by {engine}"
                ));
                diag.push("institution: from the image, not in the page text".to_owned());
            }
        }
    }
    if r.account_last4.is_none() {
        if let Some((_, printed)) = first_str("account_number") {
            let digits: String = printed.chars().filter(char::is_ascii_digit).collect();
            let ends_in_digits = printed
                .trim()
                .chars()
                .rev()
                .take(4)
                .all(|c| c.is_ascii_digit());
            let at = find_text(pages, &printed)
                .or_else(|| (!strict).then(|| page_only(first_page(answers, "account_number"))));
            match at {
                Some(at) if digits.len() >= 4 && ends_in_digits => {
                    r.account_last4 = Some(Found {
                        value: digits[digits.len() - 4..].to_owned(),
                        printed,
                        at,
                    });
                    model_fields.push("account_last4".to_owned());
                }
                _ => diag.push("account number: not found in the page text; left out".to_owned()),
            }
        }
    }
    if r.period.is_none() {
        let from = first_str("period_from");
        let to = first_str("period_to");
        if let (Some((_, a)), Some((_, b))) = (&from, &to) {
            match (
                read::parse_date(a, order),
                read::parse_date(b, order),
                find_date(pages, a, order)
                    .or_else(|| (!strict).then(|| page_only(first_page(answers, "period_from")))),
            ) {
                (Some(d0), Some(d1), Some(at))
                    if d0 <= d1 && (!strict || find_date(pages, b, order).is_some()) =>
                {
                    r.period = Some(Found {
                        value: (d0, d1),
                        printed: format!("{a} to {b}"),
                        at,
                    });
                    model_fields.push("period".to_owned());
                }
                _ => diag.push(
                    "period: dates not readable or not in the page text; left out".to_owned(),
                ),
            }
        }
    }

    // Labelled values of this type's schema, from the pages they belong on (a passport's from
    // its bio page: a visa prints its own issue and expiry dates).
    let from = read_spec((r.doc_type, r.jurisdiction).into(), packs).values_from;
    let value_pages: Vec<PageAnswer> = if from.is_empty() {
        answers.to_vec()
    } else {
        answers
            .iter()
            .filter(|a| {
                a.json["page_kind"]
                    .as_str()
                    .is_some_and(|k| from.iter().any(|f| f == k))
            })
            .cloned()
            .collect()
    };
    let spec = packs.schema((r.doc_type, r.jurisdiction));
    for f in &spec.fields {
        if r.facts.iter().any(|x| x.field == f.id) {
            continue;
        }
        // A closing value is on the last page that gives one (earlier pages may print a
        // carried-forward balance); everything else on the first.
        let ordered: Vec<&PageAnswer> = if f.id.starts_with("closing") {
            value_pages.iter().rev().collect()
        } else {
            value_pages.iter().collect()
        };
        let Some((page, printed)) = ordered.iter().find_map(|a| {
            a.json["values"][f.id.as_str()]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| (a.page, s.to_owned()))
        }) else {
            continue;
        };
        match f.kind {
            FieldKind::Money => {
                let Some(mut value) = money(&printed, any()) else {
                    diag.push(format!("{}: not an amount; left out", f.id));
                    continue;
                };
                if f.id.starts_with("total_") {
                    // "-1,175.35" under "Withdrawals": the label already says which way.
                    value = value.abs();
                }
                let found = find_labelled(pages, page, value, &cues(&f.id, &f.label), order)
                    .or_else(|| (!strict).then(|| (page_only(page), printed.clone())));
                match found {
                    Some((at, token)) => {
                        r.facts.push(Fact {
                            field: f.id.clone(),
                            printed: token,
                            value: Some(value),
                            date: None,
                            at,
                        });
                        model_fields.push(f.id.clone());
                    }
                    None => diag.push(format!("{}: not found in the page text; left out", f.id)),
                }
            }
            FieldKind::Text | FieldKind::Date => {
                match find_text(pages, &printed).or_else(|| (!strict).then(|| page_only(page))) {
                    Some(at) => {
                        r.facts.push(Fact {
                            field: f.id.clone(),
                            date: (f.kind == FieldKind::Date)
                                .then(|| read::parse_date(&printed, order))
                                .flatten(),
                            printed,
                            value: None,
                            at,
                        });
                        model_fields.push(f.id.clone());
                    }
                    None => diag.push(format!("{}: not found in the page text; left out", f.id)),
                }
            }
        }
    }

    // Transactions: the model's rows replace the rules' when the rules found none, or when the
    // rules' rows do not add up and the model's do.
    if spec.table.is_some() {
        let period = r.period.as_ref().map(|p| p.value);
        let (rows, dropped) = model_rows(pages, answers, order, period, any(), strict);
        let read_count: usize = answers
            .iter()
            .map(|a| a.json["transactions"].as_array().map_or(0, Vec::len))
            .sum();
        diag.push(format!(
            "model rows: {read_count} read, {} found on the page, {dropped} left out",
            rows.len()
        ));
        let indian = r.currency.as_ref().is_some_and(|c| c.as_str() == "INR");
        // "Adds up" needs at least one check that could fail.
        let adds_up = |rows: &[Txn]| {
            let checks = read::statement_checks(&r.facts, rows, indian);
            !rows.is_empty() && !checks.is_empty() && checks.iter().all(|c| c.ok)
        };
        let take = if strict {
            let base_ok = adds_up(&r.transactions);
            !rows.is_empty() && (r.transactions.is_empty() || (!base_ok && adds_up(&rows)))
        } else {
            !rows.is_empty()
        };
        if take {
            r.transactions = rows;
            model_fields.push("transactions".to_owned());
        }
        if strict && dropped > 0 && model_fields.iter().any(|f| f == "transactions") {
            r.concerns.push(format!(
                "{dropped} row(s) the model read could not be found in the page text and were left out."
            ));
        }
        if strict {
            r.checks = read::statement_checks(&r.facts, &r.transactions, indian);
        }
    }

    let undated = packs
        .type_def((r.doc_type, r.jurisdiction))
        .is_some_and(|t| t.period_from == "none");
    let table = packs
        .type_def((r.doc_type, r.jurisdiction))
        .is_some_and(|d| d.table);
    reassess(&mut r, pages, strict, undated, table);
    if !model_fields.is_empty() && !strict {
        r.reasons.push(format!("Values read by {engine}"));
    } else if !model_fields.is_empty() {
        r.reasons.push(format!(
            "Values read by {engine}; each was found in the page text and the arithmetic was checked by Pramanam's code"
        ));
    }
    r.diagnostics
        .extend(diag.into_iter().map(|d| format!("model: {d}")));
    (r, model_fields)
}

/// Whether a label and value the model gave are a printed pair, and not a heading or an
/// instruction it copied: the two differ, neither is the other cut short, and the label is not
/// a whole sentence. Says nothing about what the words mean.
fn is_pair(label: &str, value: &str) -> bool {
    /// Letters and digits from which one text inside the other is a copy, not a coincidence.
    const COPIED: usize = 24;
    let l = read::compact(label);
    let v = read::compact(value);
    if l.is_empty() || v.is_empty() || l == v {
        return false;
    }
    if l.len().min(v.len()) >= COPIED && (l.contains(&v) || v.contains(&l)) {
        return false;
    }
    let words = label.split_whitespace().count();
    words <= 16 && !(label.trim_end().ends_with('.') && words > 6)
}

/// Confidence and concerns again, after the model filled values in.
/// Said when no dates were read; taken back when the page names its year in words.
pub const NO_PERIOD: &str = "No period or year printed on the document.";

/// `statement`: the type has a transaction table, so finding no row is worth saying.
fn reassess(r: &mut Reading, pages: &[PageText], strict: bool, undated: bool, statement: bool) {
    let mut concerns: Vec<String> = r
        .concerns
        .iter()
        .filter(|c| c.contains("could not be found in the page text"))
        .cloned()
        .collect();
    if strict && pages.iter().all(|p| p.lines.is_empty()) {
        concerns.push("No text could be read on this document, even with OCR.".to_owned());
    } else if r.doc_type == DocumentType::Other && (strict || r.meta.kind.is_none()) {
        concerns.push("Pramanam does not recognise this kind of document.".to_owned());
    } else {
        // A note or a list need not have an issuer; a known kind of document does.
        if r.institution.is_none() && (strict || r.doc_type != DocumentType::Other) {
            concerns.push("No institution name found on the document.".to_owned());
        }
        if !undated && r.period.is_none() && (strict || r.meta.issued.is_none()) {
            concerns.push(NO_PERIOD.to_owned());
        }
        for c in r.checks.iter().filter(|c| !c.ok) {
            concerns.push(c.detail.clone());
        }
        if statement && r.transactions.is_empty() {
            concerns.push("No transactions were found.".to_owned());
        }
    }
    let institution_from_image = r
        .reasons
        .iter()
        .any(|x| x.starts_with("Institution name read from the page image"));
    if institution_from_image && strict {
        concerns.push("The institution's name is only in the logo: please check it.".to_owned());
    }
    let unsure = !concerns.is_empty()
        || (strict
            && statement
            && !(r.transactions.len() >= 3
                && !r.checks.is_empty()
                && r.checks.iter().all(|c| c.ok)));
    r.confidence = if unsure {
        Confidence::Low
    } else {
        Confidence::High
    };
    r.concerns = concerns;
}

fn money(printed: &str, currency: Currency) -> Option<Decimal> {
    static MARK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s*\b(cr|dr)\.?\s*$").expect("regex"));
    let mut s = printed.trim().to_owned();
    let mut negative = false;
    if let Some(m) = MARK.captures(&s) {
        negative = m[1].eq_ignore_ascii_case("dr");
        s = MARK.replace(&s, "").trim().to_owned();
    }
    let s = s.replace(' ', "");
    let mut v = Amount::parse(&s, currency).ok()?.value;
    if negative {
        v.set_sign_negative(true);
    }
    Some(v)
}

/// A row's date. Statements often print rows without the year ("03/05", "Jan 05"): code takes
/// the year that puts the day inside the statement period, and leaves the row out if none does.
fn row_date(
    printed: &str,
    order: DateOrder,
    period: Option<(NaiveDate, NaiveDate)>,
) -> Option<NaiveDate> {
    if let Some(d) = read::parse_date(printed, order) {
        return Some(d);
    }
    let (from, to) = period?;
    let mut years = vec![from.year()];
    if to.year() != from.year() {
        years.push(to.year());
    }
    // With the order unknown, both readings are tried: only one may fall inside the period.
    let orders: &[DateOrder] = match order {
        DateOrder::Unknown => &[DateOrder::DayFirst, DateOrder::MonthFirst],
        _ => std::slice::from_ref(&order),
    };
    let mut hits: Vec<NaiveDate> = Vec::new();
    for o in orders {
        for y in &years {
            let candidates = [
                format!("{} {y}", printed.trim().replace('/', " ")),
                format!("{}/{y}", printed.trim()),
            ];
            if let Some(d) = candidates.iter().find_map(|c| read::parse_date(c, *o)) {
                if d >= from && d <= to && !hits.contains(&d) {
                    hits.push(d);
                }
            }
        }
    }
    (hits.len() == 1).then(|| hits[0])
}

/// "B/F", "Opening Balance", "Balance carried forward" and the like.
fn is_balance_line(description: &str) -> bool {
    const LINES: [&str; 11] = [
        "bf",
        "cf",
        "broughtforward",
        "carriedforward",
        "balanceforward",
        "openingbalance",
        "closingbalance",
        "balancebroughtforward",
        "balancecarriedforward",
        "beginningbalance",
        "endingbalance",
    ];
    let d = read::compact(description);
    LINES.iter().any(|k| d == *k) || (d.len() < 30 && LINES[2..].iter().any(|k| d.contains(k)))
}

static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d[\d,]*(?:\.\d+)?").expect("regex"));

/// Numbers printed on a line, as (absolute value, printed token).
fn numbers_in(text: &str) -> Vec<(Decimal, String)> {
    NUMBER
        .find_iter(text)
        .filter_map(|m| {
            let digits: String = m.as_str().chars().filter(|c| *c != ',').collect();
            Decimal::from_str_exact(&digits)
                .ok()
                .map(|d| (d, m.as_str().to_owned()))
        })
        .collect()
}

/// The page only, with no box: where a value is when it could not be found in the page text.
fn page_only(page: u32) -> Loc {
    Loc {
        page,
        line: 0,
        x0: 0.0,
        top: 0.0,
        x1: 0.0,
        bottom: 0.0,
    }
}

/// The first page whose answer gives `key`.
fn first_page(answers: &[PageAnswer], key: &str) -> u32 {
    answers
        .iter()
        .find(|a| a.json[key].as_str().is_some_and(|s| !s.trim().is_empty()))
        .map_or(1, |a| a.page)
}

fn page_loc(pages: &[PageText], page: u32) -> Loc {
    pages
        .iter()
        .find(|p| p.page == page)
        .and_then(|p| p.lines.first().map(|l| read::line_loc(p.page, 0, l)))
        .unwrap_or(Loc {
            page,
            line: 0,
            x0: 0.0,
            top: 0.0,
            x1: 0.0,
            bottom: 0.0,
        })
}

fn all_lines(pages: &[PageText]) -> impl Iterator<Item = (Loc, String)> + '_ {
    pages.iter().flat_map(|p| {
        p.lines
            .iter()
            .enumerate()
            .map(move |(i, l)| (read::line_loc(p.page, i, l), l.text()))
    })
}

fn find_text(pages: &[PageText], needle: &str) -> Option<Loc> {
    let n = read::compact(needle);
    if n.is_empty() {
        return None;
    }
    all_lines(pages)
        .find(|(_, t)| read::compact(t).contains(&n))
        .map(|(loc, _)| loc)
}

fn find_date(pages: &[PageText], printed: &str, order: DateOrder) -> Option<Loc> {
    let d = read::parse_date(printed, order)?;
    all_lines(pages)
        .find(|(_, t)| read::dates_in(t, order).iter().any(|(x, _)| *x == d))
        .map(|(loc, _)| loc)
}

/// Words that must stand next to a labelled value (on its line or the line above), so a number
/// that merely appears somewhere on the page is not taken for it.
fn cues(field: &str, label: &str) -> Vec<String> {
    let list: &[&str] = match field {
        "opening_balance" => &[
            "opening",
            "open",
            "bf",
            "broughtforward",
            "beginning",
            "previousbalance",
            "startingbalance",
        ],
        "closing_balance" => &[
            "closing",
            "close",
            "cf",
            "carriedforward",
            "ending",
            "endingbalance",
            "newbalance",
        ],
        "total_debits" => &[
            "withdraw",
            "debit",
            "subtraction",
            "paidout",
            "payments",
            "totaldr",
        ],
        "total_credits" => &[
            "deposit", "credit", "addition", "paidin", "receipts", "totalcr",
        ],
        _ => &[],
    };
    if !list.is_empty() {
        return list.iter().map(|s| (*s).to_owned()).collect();
    }
    label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 3)
        .map(str::to_lowercase)
        .collect()
}

/// The first line with this amount and one of `cues` on it or on the line above, on `page`
/// first. A total is never taken from a dated (transaction) line. Returns the line and the
/// printed token.
fn find_labelled(
    pages: &[PageText],
    page: u32,
    value: Decimal,
    cues: &[String],
    order: DateOrder,
) -> Option<(Loc, String)> {
    let target = value.abs();
    let mut lines: Vec<(Loc, String, String)> = Vec::new();
    for p in pages {
        let mut above = String::new();
        for (i, l) in p.lines.iter().enumerate() {
            let t = l.text();
            lines.push((read::line_loc(p.page, i, l), t.clone(), above.clone()));
            above = t;
        }
    }
    lines.sort_by_key(|(l, _, _)| (l.page != page, l.page, l.line));
    let total = cues.iter().any(|c| c == "withdraw" || c == "deposit");
    lines.into_iter().find_map(|(loc, t, above)| {
        if total && starts_with_date(&t, order) {
            return None;
        }
        let here = read::compact(&t);
        let up = read::compact(&above);
        let labelled = cues
            .iter()
            .any(|c| here.contains(c.as_str()) || up.contains(c.as_str()));
        if !labelled {
            return None;
        }
        numbers_in(&t)
            .into_iter()
            .find(|(d, _)| *d == target)
            .map(|(_, tok)| (loc, tok))
    })
}

fn starts_with_date(text: &str, order: DateOrder) -> bool {
    let head: String = text.chars().take(16).collect();
    !read::dates_in(&head, order).is_empty()
}

/// The model's rows that can be found in the page text: a line with the row's date, with every
/// amount of the row on that line or the two below it (descriptions wrap). Rows are matched in
/// page order. Returns the rows kept and how many were left out.
fn model_rows(
    pages: &[PageText],
    answers: &[PageAnswer],
    order: DateOrder,
    period: Option<(NaiveDate, NaiveDate)>,
    currency: Currency,
    strict: bool,
) -> (Vec<Txn>, usize) {
    let mut out = Vec::new();
    let mut dropped = 0;
    for a in answers {
        let empty = PageText {
            page: a.page,
            width: 0.0,
            height: 0.0,
            lines: Vec::new(),
        };
        let page = pages.iter().find(|p| p.page == a.page).unwrap_or(&empty);
        let texts: Vec<String> = page.lines.iter().map(|l| l.text()).collect();
        let mut cursor = 0usize;
        for row in a.json["transactions"].as_array().into_iter().flatten() {
            let s = |k: &str| {
                row[k]
                    .as_str()
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_owned)
            };
            let Some(date_printed) = s("date") else {
                dropped += 1;
                continue;
            };
            let Some(date) = row_date(&date_printed, order, period) else {
                dropped += 1;
                continue;
            };
            if s("description").is_some_and(|d| is_balance_line(&d)) {
                // An opening, closing or carried-forward line: not a transaction.
                continue;
            }
            let side = match row["direction"].as_str() {
                Some("out") => "debit",
                Some("in") => "credit",
                _ => {
                    dropped += 1;
                    continue;
                }
            };
            let mut amounts: BTreeMap<&str, (String, Decimal)> = BTreeMap::new();
            let mut unreadable = false;
            for (key, field) in [(side, "amount"), ("balance", "balance")] {
                if let Some(p) = s(field) {
                    match money(&p, currency.clone()) {
                        Some(v) => {
                            let v = if key == "balance" { v } else { v.abs() };
                            amounts.insert(key, (p, v));
                        }
                        None => unreadable = true,
                    }
                }
            }
            if unreadable || !amounts.contains_key(side) {
                dropped += 1;
                continue;
            }
            let printed_key = read::compact(&date_printed);
            let matches = |i: usize| -> Option<BTreeMap<&str, String>> {
                let has_date = read::dates_in(&texts[i], order)
                    .iter()
                    .any(|(d, _)| *d == date)
                    || read::compact(&texts[i]).starts_with(&printed_key);
                if !has_date {
                    return None;
                }
                let window: Vec<(Decimal, String)> = (i..texts.len().min(i + 3))
                    .flat_map(|j| numbers_in(&texts[j]))
                    .collect();
                let mut tokens = BTreeMap::new();
                for (k, (_, v)) in &amounts {
                    let (_, tok) = window.iter().find(|(d, _)| *d == v.abs())?;
                    tokens.insert(*k, tok.clone());
                }
                Some(tokens)
            };
            let hit = (cursor..texts.len())
                .chain(0..cursor.min(texts.len()))
                .find_map(|i| matches(i).map(|t| (i, t)));
            let (at, tokens) = match hit {
                Some((i, tokens)) => {
                    cursor = i + 1;
                    (read::line_loc(page.page, i, &page.lines[i]), tokens)
                }
                // Not found in the text (or no text): kept as the model read it, on its page.
                None if !strict => (
                    page_only(page.page),
                    amounts.iter().map(|(k, (p, _))| (*k, p.clone())).collect(),
                ),
                None => {
                    dropped += 1;
                    continue;
                }
            };
            let found = |k: &str| {
                amounts.get(k).map(|(_, v)| Found {
                    value: *v,
                    printed: tokens.get(k).cloned().unwrap_or_default(),
                    at: at.clone(),
                })
            };
            out.push(Txn {
                date,
                date_printed,
                description: s("description").unwrap_or_default(),
                debit: found("debit"),
                credit: found("credit"),
                balance: found("balance"),
                at,
            });
        }
    }
    (out, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pack in packs/.
    fn all_packs() -> Packs {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs");
        let (p, problems) = Packs::load(&[dir]);
        assert!(problems.is_empty(), "{problems:?}");
        p
    }

    #[test]
    fn a_1099_b_records_every_reported_sale_detail() {
        let p = all_packs();
        let t = DocumentType::Form1099B;
        let s = json_schema(t, &p);
        let props = &s["properties"];
        assert!(
            props["tables"].is_null(),
            "the pack's list replaces generic tables"
        );
        assert_eq!(props["sales"]["maxItems"], json!(120));
        let cols = &props["sales"]["items"]["properties"];
        for c in [
            "description",
            "security",
            "ticker",
            "quantity",
            "acquired",
            "sold",
            "proceeds",
            "cost_basis",
            "accrued_market_discount",
            "wash_sale_loss_disallowed",
            "gain_loss",
            "gain_loss_type",
            "collectibles_or_qof",
            "noncovered_security",
            "reported_to_irs",
            "form_8949_checkbox",
        ] {
            assert!(cols[c].is_object(), "{c}");
        }
        for f in [
            "loss_not_allowed",
            "basis_reported_to_irs",
            "closed_contract_profit_loss",
            "unrealized_open_contracts_prior",
            "unrealized_open_contracts_current",
            "aggregate_profit_loss",
            "bartering",
            "state",
            "state_id",
            "state_tax_withheld",
        ] {
            assert!(props["values"]["properties"][f].is_object(), "{f}");
        }
        let mut json = json!({"document_type": "1099-b", "values": {}, "sales": [
            {"description": "10 sh. Acme Corp ACME", "security": "Acme Corp", "ticker": "ACME",
             "quantity": "10", "acquired": "01/02/2025", "sold": "03/04/2025",
             "proceeds": "1,234.56", "cost_basis": "1,100.00", "accrued_market_discount": "",
             "wash_sale_loss_disallowed": "", "gain_loss": "134.56", "gain_loss_type": "Long-term",
             "collectibles_or_qof": "", "noncovered_security": "", "reported_to_irs": "Gross",
             "form_8949_checkbox": "A"},
            {"description": "2 sh. Example Fund", "security": "Example Fund", "ticker": "",
             "quantity": "2", "acquired": "", "sold": "05/06/2025", "proceeds": "200.00",
             "cost_basis": "", "accrued_market_discount": "", "wash_sale_loss_disallowed": "",
             "gain_loss": "", "gain_loss_type": "", "collectibles_or_qof": "",
             "noncovered_security": "X", "reported_to_irs": "Net", "form_8949_checkbox": "B"}
        ]});
        fold_lists(&mut json, t, &p);
        let m = metadata(&[PageAnswer { page: 1, json }]);
        assert_eq!(m.tables.len(), 1);
        let tb = &m.tables[0];
        assert_eq!(tb.title.as_deref(), Some("Security sales"));
        assert_eq!(
            tb.columns,
            [
                "Description (box 1a)",
                "Security",
                "Ticker",
                "Quantity",
                "Date acquired (box 1b)",
                "Date sold or disposed (box 1c)",
                "Proceeds (box 1d)",
                "Cost or other basis (box 1e)",
                "Accrued market discount (box 1f)",
                "Wash sale loss disallowed (box 1g)",
                "Gain or loss",
                "Type of gain or loss (box 2)",
                "Collectibles or QOF (box 3)",
                "Noncovered security (box 5)",
                "Reported to IRS (box 6)",
                "Applicable Form 8949 checkbox",
            ]
        );
        assert_eq!(
            tb.rows[0][..3],
            ["10 sh. Acme Corp ACME", "Acme Corp", "ACME"]
        );
        assert_eq!(tb.rows[1][2], "");
        assert_eq!(tb.rows[1][15], "B");
    }

    #[test]
    fn a_brokerage_statement_keeps_buys_and_sells() {
        let p = all_packs();
        let t = DocumentType::BrokerageStatement;
        let s = json_schema(t, &p);
        assert!(s["properties"]["trades"]["items"]["properties"]["side"].is_object());
        let mut json = json!({"document_type": "brokerage-statement", "values": {}, "transactions": [],
        "trades": [
            {"date": "01/15/2025", "side": "Buy", "security": "Acme Corp", "ticker": "ACME",
             "quantity": "10", "price": "110.00", "amount": "1,100.00", "fees": "4.95",
             "settle_date": "01/17/2025", "description": "Bought 10 shares"},
            {"date": "03/04/2025", "side": "Sell", "security": "Acme Corp", "ticker": "ACME",
             "quantity": "10", "price": "123.45", "amount": "1,234.50", "fees": "4.95",
             "settle_date": "03/06/2025", "description": "Sold 10 shares"}
        ]});
        fold_lists(&mut json, t, &p);
        let m = metadata(&[PageAnswer { page: 1, json }]);
        let tb = m
            .tables
            .iter()
            .find(|t| t.title.as_deref() == Some("Brokerage activity"))
            .unwrap();
        assert_eq!(tb.columns[1], "Side or activity");
        assert_eq!(tb.rows[0][1], "Buy");
        assert_eq!(tb.rows[1][1], "Sell");
    }

    #[test]
    fn retirement_and_metals_statements_keep_account_and_metal_detail() {
        let p = all_packs();
        let r = DocumentType::from_id("retirement-statement");
        let rs = json_schema(r, &p);
        assert!(rs["properties"]["values"]["properties"]["account_kind"].is_object());
        assert!(rs["properties"]["retirement_activity"]["items"]["properties"]["side"].is_object());
        let mut rj = json!({"document_type": "retirement-statement", "values": {}, "retirement_activity": [
            {"date": "04/01/2025", "side": "Roth conversion", "description": "Traditional IRA to Roth IRA",
             "security": "", "quantity": "", "amount": "5,000.00", "federal_tax_withheld": "", "account": "••1234"}
        ]});
        fold_lists(&mut rj, r, &p);
        let rm = metadata(&[PageAnswer { page: 1, json: rj }]);
        let rt = rm
            .tables
            .iter()
            .find(|t| t.title.as_deref() == Some("Retirement account activity"))
            .unwrap();
        assert_eq!(rt.rows[0][1], "Roth conversion");

        let m = DocumentType::from_id("precious-metals-statement");
        let ms = json_schema(m, &p);
        assert!(ms["properties"]["metal_activity"]["items"]["properties"]["purity"].is_object());
        let mut mj = json!({"document_type": "precious-metals-statement", "values": {}, "metal_activity": [
            {"date": "01/15/2025", "side": "Buy", "metal": "Gold", "form": "Bar",
             "description": "10 oz bar", "purity": ".9999", "quantity": "1", "weight": "10 oz",
             "spot_price": "2,650.00", "premium": "120.00", "amount": "26,620.00", "fees": "25.00",
             "tax": "0.00", "reference": "INV-1001"},
            {"date": "09/18/2025", "side": "Sell", "metal": "Gold", "form": "Bar",
             "description": "10 oz bar", "purity": ".9999", "quantity": "1", "weight": "10 oz",
             "spot_price": "3,610.00", "premium": "60.00", "amount": "36,700.00", "fees": "30.00",
             "tax": "0.00", "reference": "BUY-2003"}
        ]});
        fold_lists(&mut mj, m, &p);
        let mm = metadata(&[PageAnswer { page: 1, json: mj }]);
        let mt = mm
            .tables
            .iter()
            .find(|t| t.title.as_deref() == Some("Precious metal activity"))
            .unwrap();
        assert_eq!(mt.rows[0][1], "Buy");
        assert_eq!(mt.rows[1][1], "Sell");
        assert_eq!(mt.rows[0][5], ".9999");
    }

    #[test]
    fn recognising_names_one_kind_the_packs_know() {
        let p = all_packs();
        let s = recognise_schema(&p);
        let kinds = s["properties"]["document_type"]["enum"].as_array().unwrap();
        assert!(kinds.contains(&json!("form-16")) && kinds.contains(&json!("other")));
        assert_eq!(s["required"], json!(["country", "document_type"]));
        // Every pack's kinds and the page fit the smallest model's window (4,096 tokens).
        let size = recognise_instructions(&p).len();
        assert!(size < 8_000, "{size} characters");
        assert!(recognise_instructions(&p).contains("- form-16: Form 16. The employer's"));
        assert_eq!(
            recognised(&json!({"document_type": "form-16"}), &p).doc_type,
            Some(DocumentType::from_id("form-16"))
        );
        assert_eq!(
            recognised(&json!({"document_type": "other"}), &p).doc_type,
            None
        );
    }

    #[test]
    fn the_country_comes_from_the_type_then_the_model_then_the_page() {
        let p = all_packs();
        let (us, ca) = (Jurisdiction::UnitedStates, Jurisdiction::Canada);
        let said =
            |c: &str| recognised(&json!({"country": c, "document_type": "other"}), &p).country;
        let bank = DocumentType::BankStatement;
        assert_eq!(country_of(bank, None, said("US"), Some(ca)), Some(us));
        assert_eq!(country_of(bank, None, said("unknown"), Some(ca)), Some(ca));
        assert_eq!(country_of(bank, None, said("other"), Some(ca)), None);
        assert_eq!(country_of(bank, Some(ca), said("US"), None), Some(ca));
        assert_eq!(country_of(bank, None, said("unknown"), None), None);
        assert_eq!(
            country_of(DocumentType::W2, None, said("CA"), None),
            Some(us)
        );
        // Reading offers only that country's kinds, with that pack's own fields.
        let kinds =
            |j| json_schema((bank, Some(j)), &p)["properties"]["document_type"]["enum"].to_string();
        assert!(kinds(us).contains("w-2") && !kinds(us).contains("form-16"));
        assert!(kinds(ca).contains("\"t4\"") && !kinds(ca).contains("w-2"));
    }

    #[test]
    fn a_forms_own_title_settles_its_type_and_a_mention_does_not() {
        let p = all_packs();
        let t = |cells: &[&str]| titled(&[page(&[cells])], &p).map(|t| t.as_str());
        assert_eq!(t(&["Payer: A Broker", "Form 1099-B"]), Some("1099-b"));
        assert_eq!(t(&["2024 Form 1099-B"]), Some("1099-b"));
        assert_eq!(t(&["Form 1099-INT (Rev. January 2024)"]), Some("1099-int"));
        assert_eq!(t(&["FORM W-2 Wage and Tax Statement"]), Some("w-2"));
        assert_eq!(t(&["T4A", "Statement of Pension, Retirement"]), Some("t4a"));
        for mention in [
            "Form 1099-B will be mailed in February",
            "Your Form 1099-B is enclosed",
            "Form 1099-BX",
            "Account Statement",
        ] {
            assert_eq!(t(&[mention]), None, "{mention}");
        }
        assert_eq!(t(&["Brokerage Statement"]), Some("brokerage-statement"));
        // An official form's title says more than a general one beside it.
        assert_eq!(t(&["Brokerage Statement", "Form 1099-B"]), Some("1099-b"));
        // A package of several forms names more than one: the model says what it is.
        assert_eq!(t(&["Form 1099-B", "Form 1099-DIV"]), None);
    }

    #[test]
    fn a_listed_institution_says_the_country() {
        let p = all_packs();
        let (us, ca, india) = (
            Some(Jurisdiction::UnitedStates),
            Some(Jurisdiction::Canada),
            Some(Jurisdiction::India),
        );
        let c = |n: &str| institution_country(n, &p);
        assert_eq!(c("ROYAL BANK OF CANADA"), ca);
        assert_eq!(c("The Bank of Nova Scotia"), ca);
        assert_eq!(c("Banque de Montréal"), ca);
        assert_eq!(c("Wells Fargo Bank, N.A."), us);
        // The longest name wins.
        assert_eq!(c("ICICI Bank Ltd"), india);
        assert_eq!(c("ICICI Bank Canada"), ca);
        assert_eq!(c("CIBC Bank USA"), us);
        assert_eq!(c("Fidelity Investments Canada ULC"), ca);
        for unsure in ["Citibank, N.A.", "TD Bankers Club", "Coral Bank", ""] {
            assert_eq!(c(unsure), None, "{unsure}");
        }
        // Heading the page counts; a payment to a bank does not, nor do two countries' banks.
        let l = |lines: &[&[&str]]| listed_country(&[page(lines)], &p);
        assert_eq!(l(&[&["Page 1", "Scotiabank"]]), ca);
        assert_eq!(
            l(&[&["Coral Bank"], &["03/04", "WELLS FARGO PAYMENT"]]),
            None
        );
        assert_eq!(
            l(&[&["Coral Bank"], &["Mar 04", "WELLS FARGO PAYMENT"]]),
            None
        );
        assert_eq!(l(&[&["Scotiabank"], &["Wells Fargo"]]), None);
        // No name is on two countries' lists.
        let mut seen = std::collections::BTreeSet::new();
        for n in p.all().iter().flat_map(|x| &x.institutions) {
            assert!(seen.insert(n.to_lowercase()), "{n} is listed twice");
        }
    }

    fn india() -> Packs {
        let mut p = Packs::default();
        p.add(
            crate::pack::Pack::from_dir(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs/finance-india"),
            )
            .unwrap(),
        );
        p
    }
    use crate::pdf::{Cell, Line};
    use crate::read::Knowledge;

    fn page(lines: &[&[&str]]) -> PageText {
        PageText {
            page: 1,
            width: 600.0,
            height: 800.0,
            lines: lines
                .iter()
                .enumerate()
                .map(|(i, cells)| Line {
                    top: 20.0 * i as f32,
                    bottom: 20.0 * i as f32 + 10.0,
                    cells: cells
                        .iter()
                        .enumerate()
                        .map(|(j, t)| Cell {
                            x0: 100.0 * j as f32,
                            x1: 100.0 * j as f32 + 90.0,
                            text: (*t).to_owned(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    fn india_packs() -> Packs {
        let mut p = Packs::default();
        p.add(
            crate::pack::Pack::from_dir(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs/finance-india"),
            )
            .unwrap(),
        );
        p
    }

    #[test]
    fn of_several_named_years_the_one_the_model_read_is_kept() {
        let packs = india_packs();
        let p = [page(&[
            &["Annual Tax Statement"],
            &["Tax Year", "2026-27"],
            &["Demand outstanding for Assessment Year 2022-23", "0.00"],
            &["Refund for Financial Year 2021-22", "120.00"],
        ])];
        let t = DocumentType::Form26As;
        let label = |n: NamedYear| match n {
            NamedYear::Found(f) => format!("{} {}", f.value.0, f.printed),
            NamedYear::Several(v) => format!("several: {}", v.join("; ")),
            NamedYear::None => "none".into(),
        };
        // The model gave the year as dates (not printed) or as the range: either picks it.
        assert_eq!(
            label(year_by_name(
                &p,
                &packs,
                t,
                &["01-04-2026".into(), "31-03-2027".into()]
            )),
            "2026-04-01 Tax Year  2026-27"
        );
        assert_eq!(
            label(year_by_name(&p, &packs, t, &["2026-27".into()])),
            "2026-04-01 Tax Year  2026-27"
        );
        // Nothing to choose by: the user decides; the first year named is never taken blindly.
        assert!(label(year_by_name(&p, &packs, t, &[])).starts_with("several: "));
        // A year the model read that the page does not name is not used.
        assert!(label(year_by_name(&p, &packs, t, &["2019-20".into()])).starts_with("several: "));
        // One year named: that one.
        let one = [page(&[&["Tax Year", "2026-27"]])];
        assert_eq!(
            label(year_by_name(&one, &packs, t, &[])),
            "2026-04-01 Tax Year  2026-27"
        );
    }

    #[test]
    fn a_summary_with_a_number_not_on_the_page_is_left_out() {
        let p = [page(&[
            &["Annual Tax Statement"],
            &["Assessment Year", "2022-23"],
        ])];
        assert_eq!(
            unprinted_number("Annual tax statement for 2022-23.", &p),
            None
        );
        assert_eq!(
            unprinted_number("Annual tax statement for the tax year 2026-27.", &p).as_deref(),
            Some("2026-27")
        );
    }

    fn statement() -> PageText {
        page(&[
            &["Statement of account"],
            &["A/c No", "000111222333"],
            &["Period", "01-04-2025 to 30-04-2025"],
            &["B/F", "1,000.00"],
            &["02-04-2025", "SALARY", "5,000.00", "6,000.00"],
            &["05-04-2025", "RENT", "2,500.00", "3,500.00"],
            &["09-04-2025", "SHOP", "500.00", "3,000.00"],
            &["C/F", "3,000.00"],
        ])
    }

    fn answer() -> Value {
        json!({
            "document_type": "bank-statement",
            "institution": "Indian Overseas Bank",
            "account_number": "000111222333",
            "period_from": "01-04-2025",
            "period_to": "30-04-2025",
            "currency": "INR",
            "values": {"opening_balance": "1,000.00", "closing_balance": "3,000.00",
                       "total_debits": null, "total_credits": null},
            "transactions": [
                {"date": "01-04-2025", "description": "B/F", "amount": "1,000.00", "direction": "in", "balance": "1,000.00"},
                {"date": "02-04-2025", "description": "SALARY", "amount": "5,000.00", "direction": "in", "balance": "6,000.00"},
                {"date": "05-04-2025", "description": "RENT", "amount": "2,500.00", "direction": "out", "balance": "3,500.00"},
                {"date": "09-04-2025", "description": "SHOP", "amount": "500.00", "direction": "out", "balance": "3,000.00"},
                {"date": "10-04-2025", "description": "MADE UP", "amount": "99.00", "direction": "out", "balance": "2,901.00"}
            ]
        })
    }

    #[test]
    fn values_must_be_on_the_page() {
        let pages = vec![statement()];
        let base = read::read(&pages, &Knowledge::default());
        let (r, fields) = merge(
            &pages,
            &[PageAnswer {
                page: 1,
                json: answer(),
            }],
            &base,
            None,
            "test model",
            true,
            &india(),
        );
        assert_eq!(r.doc_type, DocumentType::BankStatement);
        assert_eq!(r.transactions.len(), 3, "the made-up row is left out");
        assert_eq!(r.account_last4.as_ref().unwrap().value, "2333");
        let fact = |f: &str| r.facts.iter().find(|x| x.field == f).unwrap();
        assert_eq!(fact("opening_balance").printed, "1,000.00");
        assert_eq!(fact("opening_balance").at.line, 3);
        assert!(r.checks.iter().all(|c| c.ok), "{:?}", r.checks);
        // The bank name is not printed: kept, but the user is asked to check it.
        assert!(r.institution.is_some());
        assert!(!r.is_confident());
        assert!(fields.contains(&"transactions".to_owned()));
        assert!(r.concerns.iter().any(|c| c.contains("1 row(s)")));
    }

    #[test]
    fn page_answers_combine_into_one_description() {
        let p1 = json!({"kind": "savings account statement", "summary": "April statement.",
            "document_date": "02-05-2025",
            "people": [{"name": "Asha Rao", "role": "account holder"}],
            "references": [{"label": "IFSC", "value": "IOBA0001234"}],
            "fields": [{"label": "Branch", "value": "Pune"}]});
        let p2 = json!({"kind": "statement", "summary": null,
            "people": [{"name": "Asha Rao", "role": null}, {"name": "Ravi Rao", "role": "nominee"}],
            "references": [{"label": "IFSC", "value": "IOBA0001234"}],
            "fields": [],
            "tables": [{"title": "Charges", "columns": ["Item", "Fee"],
                        "rows": [["SMS", "15.00"], ["", ""]]}]});
        let m = metadata(&[
            PageAnswer { page: 1, json: p1 },
            PageAnswer { page: 2, json: p2 },
        ]);
        assert_eq!(m.kind.as_deref(), Some("savings account statement"));
        assert_eq!(m.summary.as_deref(), Some("April statement."));
        assert_eq!(m.people.len(), 2, "the same person once");
        assert_eq!(m.people[1].page, 2);
        assert_eq!(m.references.len(), 1);
        assert_eq!(m.tables[0].rows.len(), 1, "empty rows dropped");
    }

    #[test]
    fn the_schema_asks_every_document_for_its_description() {
        for t in [DocumentType::BankStatement, DocumentType::Other] {
            let s = json_schema(t, &india());
            for k in [
                "kind",
                "summary",
                "document_date",
                "people",
                "references",
                "fields",
            ] {
                assert!(s["properties"][k].is_object(), "{k}");
            }
        }
        assert!(json_schema(DocumentType::Other, &india())["properties"]["tables"].is_object());
        assert!(
            json_schema(DocumentType::BankStatement, &india())["properties"]["tables"].is_null()
        );
    }

    #[test]
    fn by_default_the_model_values_are_kept_as_read() {
        let pages = vec![statement()];
        let hint = read::read(&pages, &Knowledge::default()).hint_only();
        let mut a = answer();
        a["values"]["total_credits"] = json!("5,000.00");
        let (r, fields) = merge(
            &pages,
            &[PageAnswer { page: 1, json: a }],
            &hint,
            None,
            "m",
            false,
            &india(),
        );
        assert_eq!(r.transactions.len(), 4, "every row the model read is kept");
        assert!(r.facts.iter().any(|f| f.field == "total_credits"));
        assert!(r.checks.is_empty(), "no checks on the document");
        assert!(r.concerns.is_empty(), "{:?}", r.concerns);
        assert!(r.is_confident());
        assert!(fields.contains(&"transactions".to_owned()));
    }

    #[test]
    fn a_total_the_page_does_not_print_is_left_out() {
        let pages = vec![statement()];
        let base = read::read(&pages, &Knowledge::default());
        let mut a = answer();
        // 5,000.00 is printed, but as a transaction, not as a total.
        a["values"]["total_credits"] = json!("5,000.00");
        let (r, _) = merge(
            &pages,
            &[PageAnswer { page: 1, json: a }],
            &base,
            None,
            "m",
            true,
            &india(),
        );
        assert!(r.facts.iter().all(|f| f.field != "total_credits"));
    }

    #[test]
    fn schema_has_the_type_fields_and_a_table_for_statements() {
        let s = json_schema(DocumentType::BankStatement, &india());
        assert!(s["properties"]["values"]["properties"]["closing_balance"].is_object());
        assert!(s["properties"]["transactions"].is_object());
        let f = json_schema(DocumentType::Form16, &india());
        assert!(f["properties"]["transactions"].is_null());
        assert!(instructions(DocumentType::Form16, &india()).contains("gross_salary"));
    }

    #[test]
    fn metadata_drops_heading_like_label_value_noise() {
        let m = metadata(&[PageAnswer {
            page: 1,
            json: json!({
                "people": [], "references": [], "tables": [],
                "fields": [
                    {"label": "Summary of 2022 Proceeds From Broker and Barter Exchange Transactions", "value": "Summary of 2022 Proceeds From Broker and Barter Exchange Transactions"},
                    {"label": "From 1099-B box numbers are shown below in bold type.", "value": "From 1099-B box numbers are shown below in bold type."},
                    {"label": "Summary of 2022 Proceeds From Broker and Barter Exchange Transactions", "value": "2022 Proceeds From Broker and Barter Exchange"},
                    {"label": "This is important tax information and is being furnished to the IRS.", "value": "Copy B"},
                    {"label": "Account number", "value": "X1234"},
                    {"label": "Name of the account holder:", "value": "A Specimen"},
                    {"label": "Summary of deposits", "value": "1,200.00"},
                    {"label": "Form 1099-INT total", "value": "45.10"},
                    {"label": "Address", "value": "Address line 1, Specimen Town"}
                ]
            }),
        }]);
        let labels: Vec<&str> = m.fields.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Account number",
                "Name of the account holder:",
                "Summary of deposits",
                "Form 1099-INT total",
                "Address"
            ]
        );
    }

    #[test]
    fn a_row_date_without_a_year_takes_the_period_year() {
        let p = Some((
            NaiveDate::from_ymd_opt(2024, 12, 15).unwrap(),
            NaiveDate::from_ymd_opt(2025, 1, 14).unwrap(),
        ));
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d);
        assert_eq!(row_date("12/20", DateOrder::MonthFirst, p), d(2024, 12, 20));
        assert_eq!(row_date("01/03", DateOrder::MonthFirst, p), d(2025, 1, 3));
        assert_eq!(row_date("Jan 05", DateOrder::MonthFirst, p), d(2025, 1, 5));
        assert_eq!(
            row_date("06/30", DateOrder::MonthFirst, p),
            None,
            "outside the period"
        );
        assert_eq!(row_date("12/20", DateOrder::MonthFirst, None), None);
    }

    #[test]
    fn rows_without_a_year_are_found_by_their_printed_date() {
        let pages = vec![page(&[
            &["Statement period: March 1, 2025 through March 31, 2025"],
            &["Deposits"],
            &["03/03", "Payroll", "1,600.00"],
            &["Withdrawals"],
            &["03/05", "Rent", "900.00"],
        ])];
        let base = read::read(&pages, &Knowledge::default());
        let a = json!({"document_type": "bank-statement", "institution": null, "account_number": null,
            "period_from": "March 1, 2025", "period_to": "March 31, 2025", "currency": "USD",
            "values": {"opening_balance": null, "closing_balance": null, "total_debits": null, "total_credits": null},
            "transactions": [
                {"date": "03/03", "description": "Payroll", "amount": "1,600.00", "direction": "in", "balance": null},
                {"date": "03/05", "description": "Rent", "amount": "900.00", "direction": "out", "balance": null}]});
        let (r, _) = merge(
            &pages,
            &[PageAnswer { page: 1, json: a }],
            &base,
            None,
            "m",
            true,
            &india(),
        );
        assert_eq!(r.transactions.len(), 2);
        assert_eq!(
            r.transactions[0].date,
            NaiveDate::from_ymd_opt(2025, 3, 3).unwrap()
        );
        assert!(r.transactions[1].debit.is_some());
    }

    #[test]
    fn dr_balances_are_negative() {
        let c: Currency = "INR".parse().unwrap();
        assert_eq!(
            money("1,234.50 Dr", c.clone()),
            Some(Decimal::new(-123450, 2))
        );
        assert_eq!(money("1,234.50 Cr", c), Some(Decimal::new(123450, 2)));
    }
}
