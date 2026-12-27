//! What packs know how to say about a vault: which documents a year is missing (from the pack's
//! expectations and the periods documents actually cover; no cadence is assumed) and the answers
//! to the pack's questions (sums done here, in code, with every row or value they came from).
//! With no pack, there are no insights.

use std::collections::BTreeMap;

use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde::Serialize;

use crate::ask::Computed;
use crate::library::{DocRecord, account_key};
use crate::model::DocumentType;
use crate::pack::{Expectation, FigureDef};
use crate::taxyear::{Jurisdiction, TaxYear};
use crate::vault::{Vault, VaultError};

/// Something a pack expects that the vault does not have.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Missing {
    /// The pack that expects it.
    pub pack: String,
    pub expectation: String,
    pub title: String,
    pub year: String,
    pub year_key: String,
    /// The account or institution concerned, if any.
    pub subject: Option<String>,
    /// For coverage and intervals: the days no document covers, as (from, to).
    pub uncovered: Vec<(NaiveDate, NaiveDate)>,
    pub detail: String,
    /// Law notes the pack cites for it.
    pub law: Vec<String>,
    /// The kind of document expected, and the section of the year it files into.
    pub doc_type: String,
    pub category: Option<String>,
}

/// One value counted by a question.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub hash: String,
    pub date: Option<NaiveDate>,
    pub label: String,
    pub value: Decimal,
    pub page: u32,
}

/// A question's answer for one tax year (and, for questions over many types, one type).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Figure {
    /// The pack whose question this answers.
    pub pack: String,
    pub question: String,
    pub title: String,
    pub year: String,
    pub year_key: String,
    /// The document type the values come from (questions over many types keep them apart:
    /// the same tax can appear on Form 16 and on Form 26AS).
    pub doc_type: String,
    pub total: Decimal,
    pub currency: Option<String>,
    pub items: Vec<Item>,
    /// Law notes the pack cites for it.
    pub law: Vec<String>,
}

/// A year of one account: the year, the account's name, and the spans its documents cover.
type Covered = (TaxYear, String, Vec<(NaiveDate, NaiveDate)>);

/// A year of one issuer: the year and the (year, month)s its documents are for.
type Months = (TaxYear, Vec<(i32, u32)>);

/// Amounts in different currencies are never added together: each has its own figure. A document
/// whose currency was not found counts with the others when they all share one.
fn one_per_currency(figures: Vec<Figure>, by_type: bool) -> Vec<Figure> {
    let (known, unknown): (Vec<Figure>, Vec<Figure>) =
        figures.into_iter().partition(|f| f.currency.is_some());
    let mut out = known;
    for u in unknown {
        let same =
            |f: &&mut Figure| f.year_key == u.year_key && (!by_type || f.doc_type == u.doc_type);
        let mut matching: Vec<&mut Figure> = out.iter_mut().filter(same).collect();
        if let [f] = matching.as_mut_slice() {
            f.total += u.total;
            f.items.extend(u.items);
        } else {
            out.push(u);
        }
    }
    out
}

/// One account's money in one month, added up in code from its statements' rows: what came
/// in, what went out, and the closing balance printed on a statement ending that month.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoneyMonth {
    pub account: String,
    pub institution: String,
    pub last4: Option<String>,
    /// `2025-04`.
    pub month: String,
    /// The tax year the month falls in, when a pack gives the calendar.
    pub year_key: Option<String>,
    pub money_in: Decimal,
    pub money_out: Decimal,
    pub closing: Option<Decimal>,
    pub currency: Option<String>,
    /// The statements these come from.
    pub documents: Vec<String>,
}

impl Vault {
    /// Money in and out per account and month, from the rows of every account's statements.
    pub fn money_by_month(&self) -> Result<Vec<MoneyMonth>, VaultError> {
        let mut by: BTreeMap<(String, String), MoneyMonth> = BTreeMap::new();
        for a in self.accounts()? {
            for h in &a.documents {
                let Some(d) = self.document(h)? else { continue };
                let entry = |by: &mut BTreeMap<(String, String), MoneyMonth>, date: NaiveDate| {
                    let month = format!("{:04}-{:02}", date.year(), date.month());
                    let year = d
                        .jurisdiction
                        .and_then(|j| self.packs().tax_year(j, date.with_day(1).unwrap_or(date)));
                    let e =
                        by.entry((a.key.clone(), month.clone()))
                            .or_insert_with(|| MoneyMonth {
                                account: a.key.clone(),
                                institution: a.institution.clone(),
                                last4: a.last4.clone(),
                                month,
                                year_key: year.as_ref().map(year_key),
                                money_in: Decimal::ZERO,
                                money_out: Decimal::ZERO,
                                closing: None,
                                currency: d.currency.clone(),
                                documents: Vec::new(),
                            });
                    if !e.documents.contains(&h.to_hex()) {
                        e.documents.push(h.to_hex());
                    }
                    (e.account.clone(), e.month.clone())
                };
                for row in self.transactions(h)? {
                    let num =
                        |s: &Option<String>| s.as_deref().and_then(|v| v.parse::<Decimal>().ok());
                    let k = entry(&mut by, row.date);
                    let e = by.get_mut(&k).expect("just added");
                    if let Some(v) = num(&row.credit) {
                        e.money_in += v;
                    }
                    if let Some(v) = num(&row.debit) {
                        e.money_out += v;
                    }
                }
                if let Some((_, end)) = d.period {
                    let closing = self
                        .facts(h)?
                        .into_iter()
                        .find(|f| f.field == "closing_balance")
                        .and_then(|f| f.value.and_then(|v| v.parse::<Decimal>().ok()));
                    if let Some(c) = closing {
                        let k = entry(&mut by, end);
                        by.get_mut(&k).expect("just added").closing = Some(c);
                    }
                }
            }
        }
        Ok(by.into_values().collect())
    }
}

fn year_key(t: &TaxYear) -> String {
    format!("{}:{}", t.jurisdiction().as_str(), t.bounds().0)
}

impl Vault {
    fn year_of(&self, d: &DocRecord) -> Option<TaxYear> {
        d.tax_year()
    }

    fn country_of_pack(&self, pack: &str) -> Option<Jurisdiction> {
        let p = self.packs().all().iter().find(|p| p.manifest.id == pack)?;
        p.country()
    }

    /// The documents a pack's expectations and figures are about: not those of another country,
    /// which another pack may be there for.
    fn of_country(&self, country: Option<Jurisdiction>, docs: &[DocRecord]) -> Vec<DocRecord> {
        docs.iter()
            .filter(|d| {
                let theirs = d.jurisdiction.or(d.doc_type.jurisdiction());
                country.is_none() || theirs.is_none() || theirs == country
            })
            .cloned()
            .collect()
    }

    /// Everything the installed packs expect but the vault lacks, up to `today`.
    pub fn missing(&self, today: NaiveDate) -> Result<Vec<Missing>, VaultError> {
        let docs = self.documents()?;
        let mut out = Vec::new();
        let exps: Vec<(String, Expectation)> = self
            .packs()
            .expectations()
            .map(|(p, e)| (p.to_owned(), e.clone()))
            .collect();
        for (pack, e) in &exps {
            let country = self.country_of_pack(pack);
            let docs = self.of_country(country, &docs);
            let before = out.len();
            let t = DocumentType::from_id(&e.doc_type);
            match e.operator.as_str() {
                "coverage" => out.extend(self.coverage(e, t, &docs, today)),
                "one-per-period" => out.extend(self.one_per_period(e, t, &docs, today)),
                "each-interval" => out.extend(self.each_month(e, t, &docs, today)),
                op => log::warn!("pack expectation {}: unknown operator {op}", e.id),
            }
            let category = self
                .packs()
                .type_def((t, country))
                .map(|d| d.category.clone());
            for m in &mut out[before..] {
                m.pack = pack.clone();
                m.law = e.law.clone();
                m.doc_type = e.doc_type.clone();
                m.category = category.clone();
            }
        }
        Ok(out)
    }

    /// For each account and tax year it has documents of type `t` in: the days of the year (up to
    /// today) that none of them covers.
    fn coverage(
        &self,
        e: &Expectation,
        t: DocumentType,
        docs: &[DocRecord],
        today: NaiveDate,
    ) -> Vec<Missing> {
        let mut by: BTreeMap<(String, String), Covered> = BTreeMap::new();
        for d in docs.iter().filter(|d| d.doc_type == t) {
            let (Some(inst), Some((from, to)), Some(j)) =
                (d.institution.as_deref(), d.period, d.jurisdiction)
            else {
                continue;
            };
            // A statement may span two years: it counts in each.
            for y in [self.packs().tax_year(j, from), self.packs().tax_year(j, to)]
                .into_iter()
                .flatten()
            {
                let label = match &d.account_last4 {
                    Some(l) => format!("{inst} ••{l}"),
                    None => inst.to_owned(),
                };
                let entry = by
                    .entry((account_key(inst, d.account_last4.as_deref()), year_key(&y)))
                    .or_insert_with(|| (y, label, Vec::new()));
                if !entry.2.contains(&(from, to)) {
                    entry.2.push((from, to));
                }
            }
        }
        let mut out = Vec::new();
        for ((_, key), (y, who, mut spans)) in by {
            let (start, end) = y.bounds();
            let end = end.min(today);
            if start > end {
                continue;
            }
            spans.sort();
            let mut gaps = Vec::new();
            let mut cursor = start;
            for (a, b) in spans {
                if a > cursor {
                    gaps.push((cursor, (a.pred_opt().unwrap_or(a)).min(end)));
                }
                if let Some(next) = b.succ_opt() {
                    cursor = cursor.max(next);
                }
                if cursor > end {
                    break;
                }
            }
            if cursor <= end {
                gaps.push((cursor, end));
            }
            gaps.retain(|(a, b)| a <= b);
            if !gaps.is_empty() {
                let days: i64 = gaps.iter().map(|(a, b)| (*b - *a).num_days() + 1).sum();
                out.push(Missing {
                    pack: String::new(),
                    expectation: e.id.clone(),
                    title: e.title.clone(),
                    year: self.packs().year_label(&y),
                    year_key: key,
                    subject: Some(who),
                    uncovered: gaps,
                    detail: if days == 1 {
                        "1 day of the year is not covered".to_owned()
                    } else {
                        format!("{days} days of the year are not covered")
                    },
                    law: Vec::new(),
                    doc_type: String::new(),
                    category: None,
                });
            }
        }
        out
    }

    /// Who a document is "per" for an expectation: nobody (`period`), its issuer, or the group
    /// member it belongs to (`account`: issuer and account number).
    fn subject_of(per: &str, d: &DocRecord) -> Option<Option<String>> {
        match per {
            "period" => Some(None),
            "issuer" => d.institution.clone().map(Some),
            "account" => d.institution.as_ref().map(|i| {
                Some(match &d.account_last4 {
                    Some(l) => format!("{i} ••{l}"),
                    None => i.clone(),
                })
            }),
            _ => d.institution.clone().map(Some),
        }
    }

    /// One document of type `t` per period (and per issuer or group member), for periods that
    /// have ended and have documents (of type `when`, if given).
    fn one_per_period(
        &self,
        e: &Expectation,
        t: DocumentType,
        docs: &[DocRecord],
        today: NaiveDate,
    ) -> Vec<Missing> {
        let when = e.when.as_deref().map(DocumentType::from_id);
        let mut wanted: BTreeMap<(String, Option<String>), TaxYear> = BTreeMap::new();
        let mut have: Vec<(String, Option<String>)> = Vec::new();
        for d in docs {
            let Some(y) = self.year_of(d) else { continue };
            let Some(subject) = Self::subject_of(&e.per, d) else {
                continue;
            };
            if d.doc_type == t {
                have.push((year_key(&y), subject.clone()));
            }
            let triggers = match when {
                Some(w) => d.doc_type == w,
                None => true,
            };
            if triggers && y.bounds().1 < today {
                wanted.insert((year_key(&y), subject), y);
            }
        }
        wanted
            .into_iter()
            .filter(|(k, _)| !have.contains(k))
            .map(|((key, subject), y)| Missing {
                pack: String::new(),
                expectation: e.id.clone(),
                title: e.title.clone(),
                year: self.packs().year_label(&y),
                year_key: key,
                subject,
                uncovered: Vec::new(),
                detail: e.detail.clone(),
                law: Vec::new(),
                doc_type: String::new(),
                category: None,
            })
            .collect()
    }

    /// For each issuer (or group member) and period: the months between its first and last
    /// document of type `t` that have none. Nothing is assumed before the first or after the
    /// last: a job that starts or ends mid-year is not a gap.
    fn each_month(
        &self,
        e: &Expectation,
        t: DocumentType,
        docs: &[DocRecord],
        today: NaiveDate,
    ) -> Vec<Missing> {
        let month = |d: NaiveDate| (d.year(), d.month());
        let mut by: BTreeMap<(String, Option<String>), Months> = BTreeMap::new();
        for d in docs.iter().filter(|d| d.doc_type == t) {
            let (Some(y), Some(subject)) = (self.year_of(d), Self::subject_of(&e.per, d)) else {
                continue;
            };
            let Some(date) = d.period.map(|p| p.1).or(d.issued) else {
                continue;
            };
            by.entry((year_key(&y), subject))
                .or_insert_with(|| (y, Vec::new()))
                .1
                .push(month(date));
        }
        let mut out = Vec::new();
        for ((key, subject), (y, mut months)) in by {
            months.sort();
            months.dedup();
            let (Some(&first), Some(&last)) = (months.first(), months.last()) else {
                continue;
            };
            let mut gaps = Vec::new();
            let mut m = first;
            while m < last {
                if !months.contains(&m) {
                    let start = NaiveDate::from_ymd_opt(m.0, m.1, 1).expect("valid month");
                    if start > today {
                        break;
                    }
                    let next = if m.1 == 12 {
                        (m.0 + 1, 1)
                    } else {
                        (m.0, m.1 + 1)
                    };
                    let end = NaiveDate::from_ymd_opt(next.0, next.1, 1)
                        .and_then(|d| d.pred_opt())
                        .expect("valid month");
                    gaps.push((start, end));
                }
                m = if m.1 == 12 {
                    (m.0 + 1, 1)
                } else {
                    (m.0, m.1 + 1)
                };
            }
            if gaps.is_empty() {
                continue;
            }
            let n = gaps.len();
            out.push(Missing {
                pack: String::new(),
                expectation: e.id.clone(),
                title: e.title.clone(),
                year: self.packs().year_label(&y),
                year_key: key,
                subject,
                uncovered: gaps,
                detail: if n == 1 {
                    format!("1 month without a {}", t.label().to_lowercase())
                } else {
                    format!("{n} months without a {}", t.label().to_lowercase())
                },
                law: Vec::new(),
                doc_type: String::new(),
                category: None,
            });
        }
        out
    }

    /// The installed packs' figures, computed for every tax year.
    pub fn figures(&self) -> Result<Vec<Figure>, VaultError> {
        let docs = self.documents()?;
        let qs: Vec<(String, FigureDef)> = self
            .packs()
            .figures()
            .map(|(p, q)| (p.to_owned(), q.clone()))
            .collect();
        let mut out = Vec::new();
        for (pack, q) in &qs {
            let country = self.country_of_pack(pack);
            let docs = self.of_country(country, &docs);
            let before = out.len();
            out.extend(match q.operator.as_str() {
                "sum-rows" => self.sum_rows(q, &docs)?,
                "sum-field" => self.sum_field(q, &docs)?,
                op => {
                    log::warn!("pack figure {}: unknown operator {op}", q.id);
                    Vec::new()
                }
            });
            for f in &mut out[before..] {
                f.pack = pack.clone();
                f.law = q.law.clone();
            }
        }
        out.sort_by(|a, b| b.year_key.cmp(&a.year_key).then(a.title.cmp(&b.title)));
        Ok(out)
    }

    fn sum_rows(&self, q: &FigureDef, docs: &[DocRecord]) -> Result<Vec<Figure>, VaultError> {
        let types: Vec<DocumentType> = q.types.iter().map(|t| DocumentType::from_id(t)).collect();
        let rows = q.rows.clone().unwrap_or_default();
        let words: Vec<String> = rows.matches.iter().map(|m| m.to_lowercase()).collect();
        let mut by: BTreeMap<(String, Option<String>), Figure> = BTreeMap::new();
        for d in docs.iter().filter(|d| types.contains(&d.doc_type)) {
            if !self.passes(q, d)? {
                continue;
            }
            let Some(j) = d.jurisdiction else { continue };
            for row in self.transactions(&d.hash)? {
                let desc = row.description.to_lowercase();
                if !words.iter().any(|w| desc.contains(w.as_str())) {
                    continue;
                }
                let amount = match rows.side.as_deref() {
                    Some("debit") => row.debit.as_deref(),
                    _ => row.credit.as_deref(),
                };
                let Some(value) = amount.and_then(|a| a.parse::<Decimal>().ok()) else {
                    continue;
                };
                let Some(y) = self.packs().tax_year(j, row.date) else {
                    continue;
                };
                let f = by
                    .entry((year_key(&y), d.currency.clone()))
                    .or_insert_with(|| self.figure(q, &y, d.doc_type, d));
                f.total += value;
                f.items.push(Item {
                    hash: d.hash.to_hex(),
                    date: Some(row.date),
                    label: row.description.clone(),
                    value,
                    page: row.page,
                });
            }
        }
        Ok(one_per_currency(by.into_values().collect(), false))
    }

    /// Whether a document passes the figure's `where` (none: every document does).
    fn passes(&self, q: &FigureDef, d: &DocRecord) -> Result<bool, VaultError> {
        let Some(w) = &q.filter else { return Ok(true) };
        let v = self.fact_value(&d.hash, &w.field)?.unwrap_or_default();
        let v = v.trim().to_lowercase();
        Ok(w.is.iter().any(|x| x.to_lowercase() == v))
    }

    fn sum_field(&self, q: &FigureDef, docs: &[DocRecord]) -> Result<Vec<Figure>, VaultError> {
        let Some(field) = q.field.as_deref() else {
            return Ok(Vec::new());
        };
        let types: Vec<DocumentType> = q.types.iter().map(|t| DocumentType::from_id(t)).collect();
        let mut by: BTreeMap<(String, &'static str, Option<String>), Figure> = BTreeMap::new();
        for d in docs.iter().filter(|d| types.contains(&d.doc_type)) {
            if !self.passes(q, d)? {
                continue;
            }
            let Some(y) = self.year_of(d) else { continue };
            for f in self
                .facts(&d.hash)?
                .into_iter()
                .filter(|f| f.field == field)
            {
                let Some(value) = f.value.as_deref().and_then(|v| v.parse::<Decimal>().ok()) else {
                    continue;
                };
                let fig = by
                    .entry((year_key(&y), d.doc_type.as_str(), d.currency.clone()))
                    .or_insert_with(|| self.figure(q, &y, d.doc_type, d));
                fig.total += value;
                fig.items.push(Item {
                    hash: d.hash.to_hex(),
                    date: d.period.map(|p| p.1).or(d.issued),
                    label: d
                        .institution
                        .clone()
                        .unwrap_or_else(|| d.doc_type.label().to_owned()),
                    value,
                    page: f.page.unwrap_or(0),
                });
            }
        }
        Ok(one_per_currency(by.into_values().collect(), true))
    }

    /// Sources for Ask beyond the documents: the figures a question names, and the packs' notes
    /// on the law whose words it uses (at most two).
    pub fn computed_for(&self, question: &str) -> Result<Vec<Computed>, VaultError> {
        let mut out = self.figures_for(question)?;
        out.extend(
            self.packs()
                .law_for(question, 2)
                .into_iter()
                .map(|n| Computed {
                    title: format!("{} ({})", n.title, n.citation),
                    text: n.body.clone(),
                    url: Some(n.url.clone()),
                }),
        );
        Ok(out)
    }

    /// Figures relevant to a question (by the words of their titles).
    fn figures_for(&self, question: &str) -> Result<Vec<Computed>, VaultError> {
        let q = question.to_lowercase();
        let words: Vec<&str> = q
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 3)
            .collect();
        // A figure is relevant when the question names a word of its title or id ("interest",
        // "salary", "rent", "tds").
        let relevant = |f: &Figure| {
            let title = format!("{} {}", f.title.to_lowercase(), f.question);
            title
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 3 && !["the", "and", "from", "with", "paid"].contains(w))
                .any(|w| words.contains(&w))
        };
        Ok(self
            .figures()?
            .into_iter()
            .filter(relevant)
            .map(|f| Computed {
                title: format!(
                    "{}, {} ({})",
                    f.title,
                    f.year,
                    DocumentType::from_id(&f.doc_type).label()
                ),
                text: format!(
                    "Total {} {} from {} value(s): {}",
                    f.total,
                    f.currency.clone().unwrap_or_default(),
                    f.items.len(),
                    f.items
                        .iter()
                        .map(|i| format!(
                            "{} {}{}",
                            i.date.map(|d| d.to_string()).unwrap_or_default(),
                            i.label,
                            format_args!(" {}", i.value)
                        ))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
                url: None,
            })
            .collect())
    }

    fn figure(&self, q: &FigureDef, y: &TaxYear, t: DocumentType, d: &DocRecord) -> Figure {
        Figure {
            pack: String::new(),
            question: q.id.clone(),
            title: q.title.clone(),
            year: self.packs().year_label(y),
            year_key: year_key(y),
            doc_type: t.as_str().to_owned(),
            total: Decimal::ZERO,
            currency: d.currency.clone(),
            items: Vec::new(),
            law: Vec::new(),
        }
    }
}
