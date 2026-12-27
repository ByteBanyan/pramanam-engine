//! The library: documents the vault has read, their facts with provenance, the user's
//! confirmations, removal, and the organised views (years, accounts, what's missing).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{NaiveDate, Utc};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::amount::Amount;
use crate::engine::{Engine, ExtractInput, PageImage};
use crate::hash::FileHash;
use crate::model::{AccountKind, DocumentType, Kind};
use crate::modelread::{self, PageAnswer};
use crate::pdf::PageText;
use crate::pdf::Pdf;
use crate::read::{self, CheckRow, Example, Knowledge, RULES_VERSION, Reading, StatementValues};
use crate::schema::{self, FieldKind};
use crate::sniff::FileKind;
use crate::taxyear::{Jurisdiction, TaxYear};
use crate::vault::{Vault, VaultError};

/// Where a document stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DocStatus {
    /// Read and filed with confidence; listed for review until the user confirms.
    Filed,
    /// Pramanam is not sure (type, institution, period or numbers): the user is asked.
    Unsure,
    /// The user confirmed or corrected it.
    Confirmed,
    /// No text to read (a scan); OCR is not built yet.
    Unreadable,
    /// A kind of file Pramanam does not read yet.
    Unsupported,
    /// Reading failed; the error is in `concerns`.
    Failed,
}

impl DocStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            DocStatus::Filed => "filed",
            DocStatus::Unsure => "unsure",
            DocStatus::Confirmed => "confirmed",
            DocStatus::Unreadable => "unreadable",
            DocStatus::Unsupported => "unsupported",
            DocStatus::Failed => "failed",
        }
    }

    fn from_db(s: &str) -> Self {
        match s {
            "filed" => DocStatus::Filed,
            "unsure" => DocStatus::Unsure,
            "confirmed" => DocStatus::Confirmed,
            "unreadable" => DocStatus::Unreadable,
            "unsupported" => DocStatus::Unsupported,
            _ => DocStatus::Failed,
        }
    }

    /// The user has to do something.
    pub fn needs_user(&self) -> bool {
        matches!(self, DocStatus::Unsure)
    }
}

/// A read document, as stored.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DocRecord {
    pub hash: FileHash,
    pub status: DocStatus,
    pub doc_type: DocumentType,
    pub reasons: Vec<String>,
    pub concerns: Vec<String>,
    pub institution: Option<String>,
    pub account_last4: Option<String>,
    pub account_kind: Option<AccountKind>,
    pub jurisdiction: Option<Jurisdiction>,
    pub currency: Option<String>,
    pub period: Option<(NaiveDate, NaiveDate)>,
    pub pages: u32,
    pub engine: String,
    pub read_at: String,
    pub confirmed_at: Option<String>,
    /// What it is in plain words, a summary and the issue date (read by the model).
    pub kind: Option<String>,
    pub summary: Option<String>,
    pub issued: Option<NaiveDate>,
    /// The pack (id and version) whose schema the document was read with, if any.
    pub pack: Option<String>,
    /// Filed under, when a pack gives the jurisdiction's calendar.
    #[serde(skip)]
    pub(crate) year: Option<TaxYear>,
}

impl DocRecord {
    /// Its type and country: what decides the pack that reads and organizes it.
    pub fn what(&self) -> Kind {
        (self.doc_type, self.jurisdiction).into()
    }

    /// The tax year this document is filed under (by the end of its period, or its issue date),
    /// if a pack gives a calendar for its jurisdiction.
    pub fn tax_year(&self) -> Option<TaxYear> {
        self.year
    }
}

/// A fact with its provenance: file, page, position, engine, time, confirmation.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactRecord {
    pub field: String,
    pub label: String,
    pub printed: String,
    pub value: Option<String>,
    pub page: Option<u32>,
    pub line: Option<u32>,
    /// x0, top, x1, bottom in points from the page's top-left.
    pub bbox: Option<[f32; 4]>,
    pub engine: String,
    pub created_at: String,
    pub confirmed: bool,
    /// `read` (from the document) or `user` (entered or changed by the user).
    pub source: String,
    /// When the user changed or removed a value: what the reader read, kept on record.
    pub read_printed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TxnRecord {
    pub seq: u32,
    /// The row as read that this one is (or started as); `None` for a row the user added.
    pub read_seq: Option<u32>,
    /// `read` (as printed) or `user` (added or changed by the user).
    pub source: String,
    pub date: NaiveDate,
    pub date_printed: String,
    pub description: String,
    pub debit: Option<String>,
    pub credit: Option<String>,
    pub balance: Option<String>,
    /// Where the row is printed; 0 for a row the user added.
    pub page: u32,
    pub line: u32,
}

/// A transaction row as the user edits it. `from_seq` names the read row it started as.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TxnInput {
    pub date: String,
    pub description: String,
    pub debit: Option<String>,
    pub credit: Option<String>,
    pub balance: Option<String>,
    pub from_seq: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRecord {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// What the user says a document is. `None` keeps what was read.
#[derive(Clone, Debug, Default)]
pub struct Correction {
    pub doc_type: Option<DocumentType>,
    pub institution: Option<String>,
    pub account_last4: Option<String>,
    pub period: Option<(NaiveDate, NaiveDate)>,
    pub jurisdiction: Option<Jurisdiction>,
}

/// One step of reading, for progress display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    Reading,
    Done,
}

/// Where in the pipeline a file's reading is, for live progress. `Filing` is told by whoever
/// stores the result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// The PDF's own text layer.
    Text,
    /// Text from pages that are pictures (OCR).
    Scan,
    /// Text in pictures on pages that also have a text layer (OCR): a scan under a typed
    /// header, a pasted screenshot.
    Pictures,
    /// The language model saying what kind of document it is, from its first page.
    Recognise,
    /// The language model reading each page.
    Model,
    /// Naming, filing and storing what was read.
    Filing,
}

/// Where the model's answer to a page goes as it streams in (see [`Readers::live`]).
pub type LiveView = Arc<dyn Fn(&str) + Send + Sync>;

/// Engines the reader may use besides its own rules: OCR for pages without text, and a model
/// for layouts the rules do not know. Either may be absent; reading then uses what there is.
#[derive(Clone, Default)]
pub struct Readers {
    pub ocr: Option<Arc<dyn Engine + Send + Sync>>,
    pub extract: Option<Arc<dyn Engine + Send + Sync>>,
    /// Asked before each page is read: `true` stops the read, which then fails with
    /// [`STOPPED`] (the caller discards it, so the document stays as it was).
    pub checkpoint: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Asked while a model works on a page, about ten times a second: `true` gives the page up
    /// at once and stops the read like the checkpoint does.
    pub stop_now: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Gets the model's answer to the page being read as it streams in ("" when a page starts),
    /// for the user to watch. Shown, never stored or logged.
    pub live: Option<LiveView>,
}

/// The error of a read stopped at a [`Readers::checkpoint`].
pub const STOPPED: &str = "stopped by the user";

impl Readers {
    /// Ask the checkpoint, if any: `Err(STOPPED)` when reading should stop.
    fn go_on(&self) -> Result<(), String> {
        match &self.checkpoint {
            Some(c) if c() => Err(STOPPED.to_owned()),
            _ => Ok(()),
        }
    }

    fn live(&self, text: &str) {
        if let Some(l) = &self.live {
            l(text);
        }
    }

    fn stop_now(&self) -> bool {
        self.stop_now.as_ref().is_some_and(|s| s())
    }

    /// Name and version of each engine, for provenance ("macOS Vision", "llama.cpp b…; model…").
    fn ocr_name(&self) -> Option<String> {
        self.ocr.as_ref().map(|e| e.info().version)
    }

    /// The reading model's name as documents record it; a document whose engine does not
    /// contain it was read by another model, or by none.
    pub fn extract_name(&self) -> Option<String> {
        self.extract.as_ref().map(|e| {
            let i = e.info();
            match i.model {
                crate::provenance::ModelRef::Pinned { name, sha256 } => {
                    format!(
                        "{}; {name} sha256:{}",
                        i.version,
                        &sha256[..12.min(sha256.len())]
                    )
                }
                crate::provenance::ModelRef::Unpinned { reported_name } => {
                    format!("{}; {reported_name} (unpinned)", i.version)
                }
                crate::provenance::ModelRef::None => i.version,
            }
        })
    }
}

/// Everything needed to read one file, taken from the vault so the slow part (OCR, a model)
/// runs without holding it.
pub struct ReadJob {
    pub hash: FileHash,
    kind: FileKind,
    path: PathBuf,
    knowledge: Knowledge,
    packs: Arc<crate::pack::Packs>,
}

/// What reading produced, to be stored by [`Vault::finish_read`].
pub struct ReadOutcome {
    result: Result<Option<Read>, String>,
}

impl ReadOutcome {
    /// The read was stopped at a checkpoint (see [`Readers::checkpoint`]): store nothing.
    pub fn stopped(&self) -> bool {
        matches!(&self.result, Err(e) if e == STOPPED)
    }
}

struct Read {
    reading: Reading,
    /// Each page's text (text layer or OCR), for search.
    texts: Vec<(u32, String)>,
    engine: String,
    /// Fields the model filled in, and the model's name for their provenance.
    model: Option<(String, Vec<String>)>,
}

impl ReadJob {
    /// Read the file. `progress` gets the phase and a short status line ("page 2 of 5").
    pub fn run(&self, readers: &Readers, progress: &mut dyn FnMut(Phase, &str)) -> ReadOutcome {
        let result = match self.kind {
            FileKind::Pdf => self.read_pdf(readers, progress).map(Some),
            FileKind::Zip => Err("archives are not documents".to_owned()),
            FileKind::Other => Ok(None),
        };
        ReadOutcome { result }
    }

    fn read_pdf(
        &self,
        readers: &Readers,
        progress: &mut dyn FnMut(Phase, &str),
    ) -> Result<Read, String> {
        readers.go_on()?;
        progress(Phase::Text, "Getting the text from the PDF");
        let pdf = Pdf::get().map_err(|e| e.to_string())?;
        let bytes = std::fs::read(&self.path).map_err(|e| e.to_string())?;
        let mut pages = pdf.text_pages(&bytes).map_err(|e| e.to_string())?;
        let mut engine = format!("{RULES_VERSION}; {}", pdf.version());
        let id = short(&self.hash);

        let mut ocr_used = false;
        // Pages without a text layer: OCR on this machine, laid out like a text layer.
        let scanned: Vec<usize> = (0..pages.len())
            .filter(|&i| pages[i].lines.is_empty())
            .collect();
        if let (false, Some(ocr)) = (scanned.is_empty(), readers.ocr.as_ref()) {
            for (n, &i) in scanned.iter().enumerate() {
                readers.go_on()?;
                progress(
                    Phase::Scan,
                    &format!("Reading the scan, page {} of {}", n + 1, scanned.len()),
                );
                let image = render(pdf, &bytes, &pages[i], 1600)?;
                match ocr.ocr(&image) {
                    Ok(out) => {
                        if let Some(layout) = out.layout {
                            pages[i].lines = layout.lines;
                        }
                    }
                    Err(e) => log::warn!("read {id}: OCR failed on page {}: {e}", i + 1),
                }
            }
            let lines: usize = scanned.iter().map(|&i| pages[i].lines.len()).sum();
            log::info!(
                "read {id}: OCR on {} page(s) without text: {lines} line(s)",
                scanned.len()
            );
            ocr_used = true;
        }

        // Pages with a text layer and pictures that may hold more text: OCR adds what is in the
        // pictures and not already in the text layer.
        if let Some(ocr) = readers.ocr.as_ref() {
            let areas = pdf.image_areas(&bytes).unwrap_or_else(|e| {
                log::warn!("read {id}: cannot list the pictures: {e}");
                Vec::new()
            });
            let mixed: Vec<usize> = (0..pages.len())
                .filter(|&i| !scanned.contains(&i))
                .filter(|&i| {
                    areas
                        .get(i)
                        .is_some_and(|a| pages[i].picture_share(a) >= crate::pdf::PICTURE_SHARE)
                })
                .collect();
            let mut added = 0;
            for (n, &i) in mixed.iter().enumerate() {
                readers.go_on()?;
                progress(
                    Phase::Pictures,
                    &format!("Reading the pictures, page {} of {}", n + 1, mixed.len()),
                );
                let image = render(pdf, &bytes, &pages[i], 1600)?;
                match ocr.ocr(&image) {
                    Ok(out) => {
                        if let Some(layout) = out.layout {
                            added += pages[i].add_from_pictures(&layout, &areas[i]);
                        }
                    }
                    Err(e) => log::warn!("read {id}: OCR failed on page {}: {e}", i + 1),
                }
            }
            if !mixed.is_empty() {
                log::info!(
                    "read {id}: pictures on {} page(s) with text: {added} line(s) added",
                    mixed.len()
                );
                ocr_used = true;
            }
        }
        if ocr_used {
            if let Some(name) = readers.ocr_name() {
                engine.push_str(&format!("; {name}"));
            }
        }

        let mut reading = read::read(&pages, &self.knowledge);
        if let Some(key) = read::heading_key(&pages) {
            // Kept so a later confirmation can teach Pramanam about this layout.
            reading.reasons.push(format!("heading:{key}"));
        }

        // The country the page's own words point to, for types several countries have.
        let page_country = reading.jurisdiction;
        // What the page proves: an official mark, else an institution the packs list.
        let mark =
            read::country_mark(&pages).or_else(|| modelread::listed_country(&pages, &self.packs));
        if !crate::DOCUMENT_CHECKS {
            // The model extracts; the rules only say what kind of document it may be, and only
            // for kinds a pack knows.
            reading = reading.hint_only();
            if !self.packs.knows(reading.doc_type) {
                reading.doc_type = DocumentType::Other;
                reading.jurisdiction = None;
            }
        }
        let mut model = None;
        // What the model read as the year, to choose among years the pages name.
        let mut year_hints: Vec<String> = Vec::new();
        if let (true, Some(llm)) = (wants_model(&reading, &self.packs), readers.extract.as_ref()) {
            let name = readers.extract_name().unwrap_or_default();
            engine.push_str(&format!("; {name}; {}", modelread::PROMPT_VERSION));
            let user_type = self.knowledge.doc_type;
            let mut t = user_type.unwrap_or(reading.doc_type);
            if t == DocumentType::Other && crate::DOCUMENT_CHECKS {
                // Most unrecognised documents are statements; the model may say otherwise.
                t = DocumentType::BankStatement;
            }
            // First, what kind of document it is and which country it is from (unless the user
            // said). Together they decide the pack whose prompt and schema read every page, and
            // how its dates and money are read.
            let mut recognised = false;
            let user_country = self.knowledge.jurisdiction;
            let mut said = modelread::Country::Unknown;
            // A document that prints its own title, or is plainly a bank statement of a country
            // already known, needs no model to say what it is.
            let title = modelread::titled(&pages, &self.packs)
                .or_else(|| {
                    let plain = user_country.or(mark).is_some()
                        && self.packs.knows(DocumentType::BankStatement)
                        && read::plain_bank_statement(&pages);
                    plain.then_some(DocumentType::BankStatement)
                })
                .filter(|_| user_type.is_none());
            if let Some(form) = title {
                log::info!("read {id}: says it is {}", form.as_str());
                reading
                    .reasons
                    .push(format!("The page says it is a {}", form.label()));
                recognised = true;
                t = form;
                reading.doc_type = form;
            }
            let unsure = (user_type.is_none() && title.is_none())
                || (user_country.or(mark).is_none() && t.jurisdiction().is_none());
            if unsure && !self.packs.known_types().is_empty() {
                match recognise(
                    llm.as_ref(),
                    readers,
                    pdf,
                    &bytes,
                    &pages,
                    &self.packs,
                    progress,
                ) {
                    Err(e) if e == STOPPED => return Err(e),
                    Ok(found) => {
                        recognised = true;
                        said = found.country;
                        let found = found
                            .doc_type
                            .filter(|_| user_type.is_none() && title.is_none());
                        if let Some(found) = found.filter(|f| *f != t) {
                            log::info!("read {id}: recognised as {}", found.as_str());
                            reading.reasons.push(format!(
                                "the reading model recognised it as a {}",
                                found.label()
                            ));
                            t = found;
                            reading.doc_type = found;
                        }
                    }
                    Err(e) => log::warn!("read {id}: could not recognise the kind: {e}"),
                }
            }
            let settle = |reading: &mut Reading, t: DocumentType, mark: Option<Jurisdiction>| {
                let j = user_country.or_else(|| modelread::country_of(t, mark, said, page_country));
                if reading.jurisdiction != j {
                    // Which dollar a "$" is depends on the country.
                    reading.jurisdiction = j;
                    reading.currency = read::currency_in(&pages, j);
                }
                Kind::from((t, j))
            };
            let kind = settle(&mut reading, t, mark);
            log::info!(
                "read {id}: country {}",
                kind.country.map_or("not known", |j| j.as_str())
            );
            match ask_model(
                llm.as_ref(),
                (&self.packs, &id, readers),
                pdf,
                &bytes,
                &pages,
                kind,
                progress,
            ) {
                Err(e) if e == STOPPED => return Err(e),
                Ok((mut answers, skipped)) => {
                    for s in skipped {
                        reading.concerns.push(s);
                    }
                    // A type the pack's words suggested changes only when the model reads the
                    // first page as another; otherwise any page may name it.
                    let said = if t == DocumentType::Other {
                        modelread::answered_type(&answers, &self.packs)
                    } else {
                        modelread::first_page_type(&answers, &self.packs)
                    };
                    // Only when recognising failed: then a page may still say what it is.
                    let other = said.filter(|s| user_type.is_none() && !recognised && *s != t);
                    // A name only in the logo is known once the model has read it: a listed
                    // institution of another country than the one it guessed.
                    let named = modelread::institution_read(&answers)
                        .and_then(|n| modelread::institution_country(&n, &self.packs))
                        .filter(|j| {
                            user_country.or(mark).is_none()
                                && t.jurisdiction().is_none()
                                && kind.country != Some(*j)
                        });
                    if other.is_some() || named.is_some() {
                        let other = other.unwrap_or(t);
                        log::info!(
                            "read {id}: reading again as {} of {}",
                            other.as_str(),
                            named.or(kind.country).map_or("?", |j| j.as_str())
                        );
                        progress(
                            Phase::Model,
                            &format!("Reading again as a {}", other.label()),
                        );
                        let mut second = reading.clone();
                        let kind = settle(&mut second, other, mark.or(named));
                        let again = ask_model(
                            llm.as_ref(),
                            (&self.packs, &id, readers),
                            pdf,
                            &bytes,
                            &pages,
                            kind,
                            progress,
                        );
                        if matches!(&again, Err(e) if e == STOPPED) {
                            return Err(STOPPED.to_owned());
                        }
                        if let Ok((again, _)) = again {
                            answers = again;
                            reading = second;
                            // The rules' guess gives way to what the model read it as.
                            reading.doc_type = other;
                            if other != t {
                                reading.reasons.push(format!(
                                    "the reading model read it as a {}",
                                    other.label()
                                ));
                            }
                        }
                    }
                    let label = "the reading model on this Mac";
                    let (merged, fields) = modelread::merge(
                        &pages,
                        &answers,
                        &reading,
                        user_type,
                        label,
                        crate::DOCUMENT_CHECKS,
                        &self.packs,
                    );
                    reading = merged;
                    model = Some((name, fields));
                    year_hints = modelread::year_hints(&answers);
                }
                Err(e) => {
                    log::warn!("read {id}: model reading failed: {e}");
                    engine.push_str(" (failed)");
                    reading
                        .concerns
                        .push(format!("The reading model could not read it: {e}"));
                }
            }
        } else if !crate::DOCUMENT_CHECKS {
            reading.concerns.push(
                "Not read yet: download the reading model in Settings → Reading Engine.".to_owned(),
            );
        }
        // A document about a whole year that names it ("Financial Year 2024-25") instead of
        // printing its dates: the pack's calendar gives the dates.
        if reading.period.is_none() {
            match modelread::year_by_name(
                &pages,
                &self.packs,
                (reading.doc_type, reading.jurisdiction),
                &year_hints,
            ) {
                modelread::NamedYear::Found(found) => {
                    log::info!(
                        "read {id}: period from the year it names (page {})",
                        found.at.page
                    );
                    reading.reasons.push(format!(
                        "Its year is named on the page: “{}”",
                        found.printed
                    ));
                    reading.period = Some(found);
                    reading.concerns.retain(|c| c != modelread::NO_PERIOD);
                    if reading.concerns.is_empty() {
                        reading.confidence = read::Confidence::High;
                    }
                }
                modelread::NamedYear::Several(names) => {
                    log::info!("read {id}: {} years named; left for the user", names.len());
                    reading.concerns.push(format!(
                        "It names several years ({}): set its period with Fix.",
                        names.join("; ")
                    ));
                }
                modelread::NamedYear::None => {
                    if self
                        .packs
                        .type_def((reading.doc_type, reading.jurisdiction))
                        .is_some_and(|t| t.year_by_name)
                    {
                        reading.concerns.push(
                            "The year it is about was not found on the page: set its period with Fix."
                                .to_owned(),
                        );
                    }
                }
            }
        }
        if reading.jurisdiction.is_none()
            && self
                .packs
                .type_def(reading.doc_type)
                .is_some_and(|d| d.any_country && d.period_from != "none")
        {
            reading.concerns.push(
                "The country it is from was not found on the page: set it with Fix to file it under a year."
                    .to_owned(),
            );
        }
        let texts = pages
            .iter()
            .map(|p| {
                let lines: Vec<String> = p.lines.iter().map(|l| l.text()).collect();
                (p.page, lines.join("\n"))
            })
            .collect();
        Ok(Read {
            reading,
            texts,
            engine,
            model,
        })
    }
}

/// The rules were not sure, or found no values where the type has some.
fn wants_model(r: &Reading, packs: &crate::pack::Packs) -> bool {
    if !crate::DOCUMENT_CHECKS {
        return r.pages > 0;
    }
    if r.pages_without_text.len() == r.pages as usize && r.pages > 0 {
        return false;
    }
    let s = packs.schema((r.doc_type, r.jurisdiction));
    !r.is_confident()
        || (s.table.is_some() && r.transactions.is_empty())
        || (!s.fields.is_empty() && r.facts.is_empty())
}

fn render(pdf: &Pdf, bytes: &[u8], page: &PageText, width: u32) -> Result<PageImage, String> {
    let png = pdf
        .render_png(bytes, page.page - 1, width)
        .map_err(|e| e.to_string())?;
    Ok(PageImage {
        png,
        page: page.page,
        points: (page.width, page.height),
    })
}

/// What kind of document this is and which country it is from, by its first page with text.
fn recognise(
    llm: &(dyn Engine + Send + Sync),
    readers: &Readers,
    pdf: &Pdf,
    bytes: &[u8],
    pages: &[PageText],
    packs: &crate::pack::Packs,
    progress: &mut dyn FnMut(Phase, &str),
) -> Result<modelread::Recognised, String> {
    let Some(page) = pages.iter().find(|p| !p.lines.is_empty()).or(pages.first()) else {
        return Ok(modelread::recognised(&serde_json::Value::Null, packs));
    };
    readers.go_on()?;
    readers.live("");
    progress(
        Phase::Recognise,
        "Recognising what kind of document it is and where it is from",
    );
    let image = render(pdf, bytes, page, 1280)?;
    let text = modelread::page_prompt(page, pages.len());
    let mut stop = |so_far: &str| {
        readers.live(so_far);
        readers.stop_now()
    };
    match llm.extract_watched(
        &modelread::recognise_instructions(packs),
        ExtractInput::Page {
            image: &image,
            text: &text,
        },
        &modelread::recognise_schema(packs),
        &mut stop,
    ) {
        Ok(v) => Ok(modelread::recognised(&v, packs)),
        Err(crate::engine::EngineError::Stopped) => Err(STOPPED.to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

/// What a model read needs besides the pages: the packs, the document's short id for the log,
/// and the readers (for the checkpoint, the stop and the live view).
type ModelJob<'a> = (&'a crate::pack::Packs, &'a str, &'a Readers);

fn ask_model(
    llm: &(dyn Engine + Send + Sync),
    job: ModelJob<'_>,
    pdf: &Pdf,
    bytes: &[u8],
    pages: &[PageText],
    t: Kind,
    progress: &mut dyn FnMut(Phase, &str),
) -> Result<(Vec<PageAnswer>, Vec<String>), String> {
    let (packs, id, readers) = job;
    let instructions = modelread::instructions(t, packs);
    let schema = modelread::json_schema(t, packs);
    let todo: Vec<&PageText> = pages
        .iter()
        // Without checks, pages with no text (a scan with no OCR here) go as images alone.
        .filter(|p| !crate::DOCUMENT_CHECKS || !p.lines.is_empty())
        .collect();
    let mut answers = Vec::new();
    // A page the model cannot read (too long for it, refused) is left out; the rest are kept.
    let mut skipped: Vec<String> = Vec::new();
    let mut first_error: Option<String> = None;
    'pages: for (n, page) in todo.iter().enumerate() {
        readers.go_on()?;
        readers.live("");
        let status = format!("Reading with the model, page {} of {}", n + 1, todo.len());
        progress(Phase::Model, &status);
        let started = std::time::Instant::now();
        let image = render(pdf, bytes, page, 1280)?;
        let text = modelread::page_prompt(page, pages.len());
        // Shows the time spent on the page, once a second, so a slow page does not look stuck.
        let mut shown = 0;
        let mut seen = 0;
        let mut stop = |so_far: &str| {
            let secs = started.elapsed().as_secs();
            if secs >= 5 && secs != shown {
                shown = secs;
                progress(
                    Phase::Model,
                    &format!("{status} · {}:{:02}", secs / 60, secs % 60),
                );
            }
            if so_far.len() != seen {
                seen = so_far.len();
                readers.live(so_far);
            }
            readers.stop_now()
        };
        let mut tries = 0;
        let json = loop {
            tries += 1;
            match llm.extract_watched(
                &instructions,
                ExtractInput::Page {
                    image: &image,
                    text: &text,
                },
                &schema,
                &mut stop,
            ) {
                Ok(v) => break v,
                Err(crate::engine::EngineError::Stopped) => return Err(STOPPED.to_owned()),
                Err(e)
                    if tries < 2
                        && matches!(
                            e,
                            crate::engine::EngineError::InvalidOutput(_)
                                | crate::engine::EngineError::CutOff(_)
                        ) =>
                {
                    log::warn!("read {id}: page {}: {e}; asking again", page.page);
                }
                Err(e) => {
                    log::warn!(
                        "read {id}: page {}: model could not read it: {e}",
                        page.page
                    );
                    skipped.push(format!(
                        "The reading model could not read page {}: {e}",
                        page.page
                    ));
                    first_error.get_or_insert(e.to_string());
                    continue 'pages;
                }
            }
        };
        log::info!(
            "read {id}: model page {}: type {}, {} row(s), values [{}] in {} ms",
            page.page,
            json["document_type"].as_str().unwrap_or("?"),
            json["transactions"].as_array().map_or(0, Vec::len),
            json["values"]
                .as_object()
                .map(|o| o
                    .iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default(),
            started.elapsed().as_millis()
        );
        // Document content: only for the scorecard tool (target `answer`, trace level); the app's
        // log stops at debug and never records it.
        log::trace!(target: "answer", "page {}: {json}", page.page);
        let mut json = json;
        modelread::fold_lists(&mut json, t, packs);
        answers.push(PageAnswer {
            page: page.page,
            json,
        });
    }
    match (answers.is_empty(), first_error) {
        (true, Some(e)) => Err(e),
        _ => Ok((answers, skipped)),
    }
}

impl Vault {
    /// Files that have not really been read, which the app reads by itself: never read, or
    /// (with `model`, the reading model's name or "" when not known yet) read only by the rules
    /// because no model was set up ("Not read yet"). Not archives, not locked originals. A
    /// document that was read is read again only when the user asks: see
    /// [`Vault::rereadable_files`]. `ocr` is unused here and kept for the caller's symmetry.
    pub fn unread_files_for(
        &self,
        ocr: bool,
        model: Option<&str>,
    ) -> Result<Vec<FileHash>, VaultError> {
        let _ = ocr;
        self.query_hashes(
            "SELECT f.hash FROM files f
             LEFT JOIN documents d ON d.hash = f.hash
             LEFT JOIN file_status s ON s.hash = f.hash
             WHERE (d.hash IS NULL
                    OR (?1 AND instr(d.engine, 'pramanam-prompt') = 0))
               AND f.kind != 'zip' AND NOT COALESCE(s.locked, 0)
             ORDER BY f.added_at, f.hash",
            params![model.is_some()],
        )
    }

    /// Documents that were read but could be read better now, offered to the user and read
    /// only when they ask: read by older rules or an older model prompt, scans that found no
    /// text before OCR was there (`ocr`), and documents another model failed to read (`model`:
    /// the reading model's name, "" when not known yet). Not what [`Vault::unread_files_for`]
    /// reads by itself.
    pub fn rereadable_files(
        &self,
        ocr: bool,
        model: Option<&str>,
    ) -> Result<Vec<FileHash>, VaultError> {
        self.query_hashes(
            "SELECT f.hash FROM files f
             JOIN documents d ON d.hash = f.hash
             LEFT JOIN file_status s ON s.hash = f.hash
             WHERE NOT (?3 AND instr(d.engine, 'pramanam-prompt') = 0)
               AND (d.engine NOT LIKE ?1 || '%'
                    OR (?2 AND d.status = 'unreadable' AND d.engine NOT LIKE '%Vision%')
                    OR (?3 AND (instr(d.engine, ?4) = 0
                                OR (?5 != '' AND instr(d.engine, '(failed)') > 0
                                    AND instr(d.engine, ?5) = 0))))
               AND f.kind != 'zip' AND NOT COALESCE(s.locked, 0)
             ORDER BY f.added_at, f.hash",
            params![
                RULES_VERSION,
                ocr,
                model.is_some(),
                modelread::PROMPT_VERSION,
                model.unwrap_or("")
            ],
        )
    }

    fn query_hashes(
        &self,
        sql: &str,
        p: impl rusqlite::Params,
    ) -> Result<Vec<FileHash>, VaultError> {
        let mut stmt = self.db.prepare(sql)?;
        let rows: Vec<String> = stmt.query_map(p, |r| r.get(0))?.collect::<Result<_, _>>()?;
        rows.iter().map(|h| parse_hash(h)).collect()
    }

    /// Documents that switching the pack `on` on may read differently: those no pack read, those
    /// a pack in `changed` (pack ids; what an add-on extends) read, and those of its country
    /// that another country's pack read because this one was off.
    pub fn read_by_packs(&self, on: &str, changed: &[String]) -> Result<Vec<FileHash>, VaultError> {
        let country = self
            .packs
            .all()
            .iter()
            .find(|p| p.manifest.id == on)
            .and_then(crate::pack::Pack::country);
        Ok(self
            .documents()?
            .into_iter()
            .filter(|d| {
                // "id version"
                let Some(id) = d.pack.as_deref().and_then(|p| p.split(' ').next()) else {
                    return true;
                };
                changed.iter().any(|c| c == id)
                    || (country.is_some() && d.jurisdiction == country && id != on)
            })
            .map(|d| d.hash)
            .collect())
    }

    /// [`Vault::unread_files_for`] with no OCR and no model.
    pub fn unread_files(&self) -> Result<Vec<FileHash>, VaultError> {
        self.unread_files_for(false, None)
    }

    /// Documents the model named `model` did not read (another model read them, or none did):
    /// what "Re-read with this model" reads. Not archives, not locked originals.
    pub fn read_by_other_models(&self, model: &str) -> Result<Vec<FileHash>, VaultError> {
        let mut stmt = self.db.prepare(
            "SELECT f.hash FROM files f
             JOIN documents d ON d.hash = f.hash
             LEFT JOIN file_status s ON s.hash = f.hash
             WHERE instr(d.engine, ?1) = 0
               AND f.kind != 'zip' AND NOT COALESCE(s.locked, 0)
             ORDER BY f.added_at, f.hash",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![model], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        rows.iter().map(|h| parse_hash(h)).collect()
    }

    /// Read every unread file with `readers`. `saved_institutions` are names the user gave
    /// elsewhere (saved passwords). `progress` is told when each file starts and ends.
    pub fn read_unread(
        &mut self,
        saved_institutions: &[String],
        readers: &Readers,
        progress: &mut dyn FnMut(&FileHash, Stage, Option<&DocRecord>),
    ) -> Result<Vec<DocRecord>, VaultError> {
        let name = readers.extract_name();
        let todo = self.unread_files_for(readers.ocr.is_some(), name.as_deref())?;
        log::info!("read: {} unread file(s)", todo.len());
        let mut out = Vec::new();
        for h in todo {
            progress(&h, Stage::Reading, None);
            let rec = self.read_file_with(&h, saved_institutions, readers)?;
            progress(&h, Stage::Done, Some(&rec));
            out.push(rec);
        }
        Ok(out)
    }

    /// Read (or read again) one file with the rules only, and store the result.
    pub fn read_file(
        &mut self,
        hash: &FileHash,
        saved_institutions: &[String],
    ) -> Result<DocRecord, VaultError> {
        self.read_file_with(hash, saved_institutions, &Readers::default())
    }

    /// Read (or read again) one file and store the result.
    pub fn read_file_with(
        &mut self,
        hash: &FileHash,
        saved_institutions: &[String],
        readers: &Readers,
    ) -> Result<DocRecord, VaultError> {
        let job = self.read_job(hash, saved_institutions)?;
        let started = std::time::Instant::now();
        let out = job.run(readers, &mut |_, _| {});
        self.finish_read(&job, out, started)
    }

    /// Take what reading `hash` needs from the vault.
    pub fn read_job(&self, hash: &FileHash, saved: &[String]) -> Result<ReadJob, VaultError> {
        let entry = self.file(hash)?.ok_or(VaultError::UnknownFile(*hash))?;
        let user = self.user_facts(hash)?;
        let said = |f: &str| user.get(f).and_then(|u| u.value.clone());
        let mut knowledge = self.knowledge(saved)?;
        knowledge.doc_type = said("doc_type").map(|t| DocumentType::from_id(&t));
        knowledge.jurisdiction = said("jurisdiction").and_then(|j| Jurisdiction::from_id(&j));
        Ok(ReadJob {
            hash: *hash,
            kind: entry.kind,
            path: self.store().path_of(hash),
            knowledge,
            packs: self.packs.clone(),
        })
    }

    /// Store what [`ReadJob::run`] produced.
    pub fn finish_read(
        &mut self,
        job: &ReadJob,
        out: ReadOutcome,
        started: std::time::Instant,
    ) -> Result<DocRecord, VaultError> {
        let hash = &job.hash;
        let confirmed = self.confirmed_at(hash)?;
        let now = Utc::now().to_rfc3339();
        let rec = match out.result {
            Ok(Some(Read {
                reading,
                texts,
                engine,
                model,
            })) => {
                for d in &reading.diagnostics {
                    log::info!("read {}: layout: {d}", short(hash));
                }
                let status = if reading.pages > 0
                    && reading.pages_without_text.len() == reading.pages as usize
                    && reading.facts.is_empty()
                    && reading.transactions.is_empty()
                    && reading.institution.is_none()
                    && reading.meta.is_empty()
                {
                    DocStatus::Unreadable
                } else if confirmed.is_some() {
                    DocStatus::Confirmed
                } else if reading.is_confident() {
                    DocStatus::Filed
                } else {
                    DocStatus::Unsure
                };
                let model = model.as_ref().map(|(n, f)| (n.as_str(), f.as_slice()));
                self.store_reading(hash, &reading, status, &engine, model, &now)?;
                self.store_page_text(hash, &texts)?;
                self.apply_user(hash, confirmed.as_deref())?;
                self.document(hash)?
                    .ok_or_else(|| VaultError::UnknownFile(*hash))?
            }
            Ok(None) => self.store_simple(
                hash,
                DocStatus::Unsupported,
                "Pramanam reads PDFs today; this kind of file is kept as it is.",
                &now,
            )?,
            Err(e) => self.store_simple(hash, DocStatus::Failed, &e, &now)?,
        };
        log::info!(
            "read {}: {} {} inst={:?} period={:?} in {} ms",
            short(hash),
            rec.status.as_str(),
            rec.doc_type.as_str(),
            rec.institution,
            rec.period,
            started.elapsed().as_millis()
        );
        Ok(rec)
    }

    fn knowledge(&self, saved: &[String]) -> Result<Knowledge, VaultError> {
        let mut institutions: BTreeSet<String> = saved.iter().cloned().collect();
        let mut stmt = self.db.prepare(
            "SELECT DISTINCT institution FROM documents
             WHERE institution IS NOT NULL AND confirmed_at IS NOT NULL",
        )?;
        for i in stmt.query_map([], |r| r.get::<_, String>(0))? {
            institutions.insert(i?);
        }
        let mut stmt = self
            .db
            .prepare("SELECT key, doc_type, institution FROM sort_examples")?;
        let examples = stmt
            .query_map([], |r| {
                Ok(Example {
                    key: r.get(0)?,
                    doc_type: DocumentType::from_id(&r.get::<_, String>(1)?),
                    institution: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(Knowledge {
            institutions: institutions.into_iter().collect(),
            examples,
            doc_type: None,
            jurisdiction: None,
        })
    }

    fn store_page_text(&self, hash: &FileHash, texts: &[(u32, String)]) -> Result<(), VaultError> {
        let h = hash.to_hex();
        self.db
            .execute("DELETE FROM page_text WHERE hash = ?1", [&h])?;
        for (page, text) in texts {
            self.db.execute(
                "INSERT INTO page_text (hash, page, text) VALUES (?1, ?2, ?3)",
                params![h, page, text],
            )?;
        }
        Ok(())
    }

    fn clear_reading(&self, hash: &FileHash) -> Result<(), VaultError> {
        let h = hash.to_hex();
        for table in ["facts", "transactions", "checks", "documents", "page_text"] {
            self.db
                .execute(&format!("DELETE FROM {table} WHERE hash = ?1"), [&h])?;
        }
        Ok(())
    }

    fn store_simple(
        &mut self,
        hash: &FileHash,
        status: DocStatus,
        concern: &str,
        now: &str,
    ) -> Result<DocRecord, VaultError> {
        self.clear_reading(hash)?;
        self.db.execute(
            "INSERT INTO documents (hash, status, doc_type, reasons, concerns, pages, engine, read_at)
             VALUES (?1, ?2, 'other', '[]', ?3, 0, ?4, ?5)",
            params![
                hash.to_hex(),
                status.as_str(),
                serde_json::to_string(&[concern]).unwrap_or_default(),
                RULES_VERSION,
                now
            ],
        )?;
        self.document(hash)?.ok_or(VaultError::UnknownFile(*hash))
    }

    fn store_reading(
        &mut self,
        hash: &FileHash,
        r: &Reading,
        status: DocStatus,
        engine: &str,
        model: Option<(&str, &[String])>,
        now: &str,
    ) -> Result<(), VaultError> {
        // Facts the model filled in name the model as their engine; the rest name the rules.
        let model_engine = model.map(|(name, _)| format!("{name}; {}", modelread::PROMPT_VERSION));
        let engine_of = |field: &str| -> String {
            match (&model_engine, model) {
                (Some(m), Some((_, fields))) if fields.iter().any(|f| f == field) => m.clone(),
                _ => engine.to_owned(),
            }
        };
        self.clear_reading(hash)?;
        let h = hash.to_hex();
        let tx = self.db.transaction()?;
        let heading = r
            .reasons
            .iter()
            .find_map(|x| x.strip_prefix("heading:"))
            .map(str::to_owned);
        let reasons: Vec<&String> = r
            .reasons
            .iter()
            .filter(|x| !x.starts_with("heading:"))
            .collect();
        tx.execute(
            "INSERT INTO documents (hash, status, doc_type, reasons, concerns, institution,
                 account_last4, account_kind, jurisdiction, currency, period_from, period_to,
                 pages, heading_key, engine, read_at, kind, summary, issued, meta, pack)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19, ?20, ?21)",
            params![
                h,
                status.as_str(),
                r.doc_type.as_str(),
                serde_json::to_string(&reasons).unwrap_or_default(),
                serde_json::to_string(&r.concerns).unwrap_or_default(),
                r.institution.as_ref().map(|f| &f.value),
                r.account_last4.as_ref().map(|f| &f.value),
                r.account_kind.map(|k| k.as_str()),
                r.jurisdiction.map(|j| j.as_str()),
                r.currency.as_ref().map(|c| c.to_string()),
                r.period.as_ref().map(|p| p.value.0.to_string()),
                r.period.as_ref().map(|p| p.value.1.to_string()),
                r.pages,
                heading,
                engine,
                now,
                r.meta.kind,
                r.meta.summary,
                r.meta.issued.map(|d| d.to_string()),
                (!r.meta.is_empty()).then(|| serde_json::to_string(&r.meta).unwrap_or_default()),
                self.packs.reader_of((r.doc_type, r.jurisdiction)),
            ],
        )?;
        let fact = |field: &str, printed: &str, value: Option<String>, at: &read::Loc| {
            tx.execute(
                "INSERT INTO facts (hash, field, printed, value, currency, page, line, x0, top, x1,
                     bottom, engine, created_at, confirmed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0)",
                params![
                    h,
                    field,
                    printed,
                    value,
                    r.currency.as_ref().map(|c| c.to_string()),
                    at.page,
                    at.line as i64,
                    at.x0,
                    at.top,
                    at.x1,
                    at.bottom,
                    engine_of(field),
                    now
                ],
            )
            .map(|_| ())
        };
        match &r.institution {
            Some(f) if r.institution_from_user => {
                tx.execute(
                    "INSERT INTO facts (hash, field, printed, value, engine, created_at, confirmed)
                     VALUES (?1, 'institution', ?2, ?2, 'user (earlier answer for this layout)', ?3, 1)",
                    params![h, f.value, now],
                )?;
            }
            Some(f) => fact("institution", &f.printed, Some(f.value.clone()), &f.at)?,
            None => {}
        }
        if let Some(f) = &r.account_last4 {
            fact("account_last4", &f.printed, Some(f.value.clone()), &f.at)?;
        }
        if let Some(f) = &r.period {
            fact(
                "period",
                &f.printed,
                Some(format!("{} to {}", f.value.0, f.value.1)),
                &f.at,
            )?;
        }
        for f in &r.facts {
            // Amounts as plain decimals, dates as ISO days: one form whatever the country prints.
            let value = f.value.map(|v| v.to_string());
            let value = value.or(f.date.map(|d| d.to_string()));
            fact(&f.field, &f.printed, value, &f.at)?;
        }
        for (i, t) in r.transactions.iter().enumerate() {
            tx.execute(
                "INSERT INTO transactions (hash, seq, date, date_printed, description, debit,
                     credit, balance, page, line)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    h,
                    i as i64,
                    t.date.to_string(),
                    t.date_printed,
                    t.description,
                    t.debit.as_ref().map(|f| f.value.to_string()),
                    t.credit.as_ref().map(|f| f.value.to_string()),
                    t.balance.as_ref().map(|f| f.value.to_string()),
                    t.at.page,
                    t.at.line as i64
                ],
            )?;
        }
        for c in &r.checks {
            tx.execute(
                "INSERT INTO checks (hash, name, ok, detail) VALUES (?1, ?2, ?3, ?4)",
                params![h, c.name, c.ok, c.detail],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The user confirms a document, optionally correcting what was read. What the user says is
    /// stored as their own facts (kept across re-reads), the document is read again as that
    /// type, and the heading is remembered so documents with the same layout are sorted alike;
    /// other documents with that heading still waiting on the user are read again too.
    pub fn confirm(
        &mut self,
        hash: &FileHash,
        fix: &Correction,
        saved_institutions: &[String],
    ) -> Result<DocRecord, VaultError> {
        let doc = self.document(hash)?.ok_or(VaultError::UnknownFile(*hash))?;
        let now = Utc::now().to_rfc3339();
        let h = hash.to_hex();
        let doc_type = fix.doc_type.unwrap_or(doc.doc_type);
        let institution = fix.institution.clone().or(doc.institution.clone());
        let last4 = fix.account_last4.clone().or(doc.account_last4.clone());
        let period = fix.period.or(doc.period);
        let jurisdiction = fix
            .jurisdiction
            .or(doc.jurisdiction)
            .or(doc_type.jurisdiction());

        self.put_user(
            hash,
            "doc_type",
            doc_type.label(),
            Some(doc_type.as_str()),
            &now,
        )?;
        if let Some(i) = &institution {
            self.put_user(hash, "institution", i, Some(i), &now)?;
        }
        if let Some(l) = &last4 {
            self.put_user(hash, "account_last4", l, Some(l), &now)?;
        }
        if let Some((from, to)) = period {
            let v = format!("{from} to {to}");
            self.put_user(hash, "period", &v, Some(&v), &now)?;
        }
        if let Some(j) = jurisdiction {
            self.put_user(hash, "jurisdiction", j.label(), Some(j.as_str()), &now)?;
        }
        self.db.execute(
            "INSERT INTO confirmations (hash, confirmed_at) VALUES (?1, ?2)
             ON CONFLICT(hash) DO UPDATE SET confirmed_at = ?2",
            params![h, now],
        )?;
        log::info!(
            "confirm {}: {} inst={:?} period={:?}",
            short(hash),
            doc_type.as_str(),
            institution,
            period
        );

        let key: Option<String> = self
            .db
            .query_row(
                "SELECT heading_key FROM documents WHERE hash = ?1",
                [&h],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(key) = &key {
            self.db.execute(
                "INSERT INTO sort_examples (key, doc_type, institution, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(key) DO UPDATE SET doc_type = ?2, institution = ?3, created_at = ?4",
                params![key, doc_type.as_str(), institution, now],
            )?;
        }
        if !crate::DOCUMENT_CHECKS {
            // What the user said is shown now. A new type is read again by the model (the app's
            // read loop picks it up), as are other unsure documents with this heading.
            self.apply_user(hash, Some(&now))?;
            // Another type, or a country whose pack reads this type its own way.
            let reader = |k: Kind| self.packs.reader_of(k);
            if doc_type != doc.doc_type
                || reader(doc.what()) != reader((doc_type, jurisdiction).into())
            {
                self.mark_unread(hash)?;
            }
            if let Some(key) = &key {
                self.db.execute(
                    "UPDATE documents SET engine = '' WHERE heading_key = ?1 AND status = 'unsure'
                     AND hash != ?2",
                    params![key, h],
                )?;
            }
            return self.document(hash)?.ok_or(VaultError::UnknownFile(*hash));
        }
        // Read again as what the user says it is: values the type-blind first reading missed
        // are found now.
        self.read_file(hash, saved_institutions)?;
        if let Some(key) = &key {
            let similar: Vec<String> = self
                .db
                .prepare(
                    "SELECT hash FROM documents
                     WHERE heading_key = ?1 AND status = 'unsure' AND hash != ?2",
                )?
                .query_map(params![key, h], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for s in similar {
                self.read_file(&parse_hash(&s)?, saved_institutions)?;
            }
        }
        self.document(hash)?.ok_or(VaultError::UnknownFile(*hash))
    }

    /// Have the document read again (by the app's read loop or `read_unread`).
    fn mark_unread(&self, hash: &FileHash) -> Result<(), VaultError> {
        self.db.execute(
            "UPDATE documents SET engine = '' WHERE hash = ?1",
            [hash.to_hex()],
        )?;
        Ok(())
    }

    /// The document's type and country as stored; `Other` when it was never read.
    fn stored_kind(&self, hash: &FileHash) -> Result<Kind, VaultError> {
        let row: Option<(String, Option<String>)> = self
            .db
            .query_row(
                "SELECT doc_type, jurisdiction FROM documents WHERE hash = ?1",
                [hash.to_hex()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (t, j) = row.unwrap_or_else(|| ("other".to_owned(), None));
        let country = j.and_then(|j| Jurisdiction::from_id(&j));
        Ok((DocumentType::from_id(&t), country).into())
    }

    fn field_label(&self, t: Kind, field: &str) -> String {
        match field {
            "institution" | "account_last4" | "period" | "doc_type" | "jurisdiction" => {
                read::field_label(field)
            }
            f => self.packs.label_of(t, f),
        }
    }

    /// What the document says, generically, as the model read it.
    pub fn meta(&self, hash: &FileHash) -> Result<Option<crate::meta::DocMeta>, VaultError> {
        let json: Option<Option<String>> = self
            .db
            .query_row(
                "SELECT meta FROM documents WHERE hash = ?1",
                [hash.to_hex()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.flatten().and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// What the user entered or confirmed for a document, by field.
    fn user_facts(&self, hash: &FileHash) -> Result<BTreeMap<String, UserFact>, VaultError> {
        let mut stmt = self
            .db
            .prepare("SELECT field, printed, value, created_at FROM user_facts WHERE hash = ?1")?;
        let rows = stmt.query_map([hash.to_hex()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                UserFact {
                    printed: r.get(1)?,
                    value: r.get(2)?,
                    created_at: r.get(3)?,
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn put_user(
        &self,
        hash: &FileHash,
        field: &str,
        printed: &str,
        value: Option<&str>,
        now: &str,
    ) -> Result<(), VaultError> {
        self.db.execute(
            "INSERT INTO user_facts (hash, field, printed, value, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(hash, field) DO UPDATE SET printed = ?3, value = ?4, created_at = ?5",
            params![hash.to_hex(), field, printed, value, now],
        )?;
        Ok(())
    }

    fn confirmed_at(&self, hash: &FileHash) -> Result<Option<String>, VaultError> {
        Ok(self
            .db
            .query_row(
                "SELECT confirmed_at FROM confirmations WHERE hash = ?1",
                [hash.to_hex()],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Put what the user said over what was read, in the document's row.
    fn apply_user(&self, hash: &FileHash, confirmed_at: Option<&str>) -> Result<(), VaultError> {
        let user = self.user_facts(hash)?;
        let h = hash.to_hex();
        let said = |f: &str| user.get(f).map(|u| u.value.clone());
        if let Some(t) = said("doc_type").flatten() {
            self.db.execute(
                "UPDATE documents SET doc_type = ?2 WHERE hash = ?1",
                params![h, t],
            )?;
        }
        for (field, column) in [
            ("institution", "institution"),
            ("account_last4", "account_last4"),
            ("jurisdiction", "jurisdiction"),
        ] {
            if let Some(v) = said(field) {
                self.db.execute(
                    &format!("UPDATE documents SET {column} = ?2 WHERE hash = ?1"),
                    params![h, v],
                )?;
            }
        }
        if let Some(Some(p)) = said("period") {
            if let Some((from, to)) = p.split_once(" to ") {
                self.db.execute(
                    "UPDATE documents SET period_from = ?2, period_to = ?3 WHERE hash = ?1",
                    params![h, from, to],
                )?;
            }
        }
        if let Some(at) = confirmed_at {
            self.db.execute(
                "UPDATE documents SET status = 'confirmed', concerns = '[]', confirmed_at = ?2
                 WHERE hash = ?1",
                params![h, at],
            )?;
        }
        Ok(())
    }

    /// The fields and table the document's type has.
    pub fn schema_of(&self, hash: &FileHash) -> Result<schema::DocSchema, VaultError> {
        let doc = self.document(hash)?.ok_or(VaultError::UnknownFile(*hash))?;
        Ok(self.packs.schema(doc.what()))
    }

    /// The user sets a field of the document's schema: `Some(text)` enters a value (empty text
    /// says it is not on the document), `None` goes back to what the reader read. What the
    /// reader read is kept either way.
    pub fn set_fact(
        &mut self,
        hash: &FileHash,
        field: &str,
        input: Option<&str>,
    ) -> Result<Vec<FactRecord>, VaultError> {
        let doc = self.document(hash)?.ok_or(VaultError::UnknownFile(*hash))?;
        let sch = self.packs.schema(doc.what());
        let spec = sch.fields.iter().find(|f| f.id == field).ok_or_else(|| {
            VaultError::Invalid(format!(
                "{} has no field \u{201c}{field}\u{201d}",
                doc.doc_type.label()
            ))
        })?;
        let now = Utc::now().to_rfc3339();
        match input.map(str::trim) {
            None => {
                self.db.execute(
                    "DELETE FROM user_facts WHERE hash = ?1 AND field = ?2",
                    params![hash.to_hex(), field],
                )?;
            }
            Some("") => self.put_user(hash, field, "", None, &now)?,
            Some(text) => {
                let value = match spec.kind {
                    FieldKind::Money => parse_money(text, doc.currency.as_deref())?,
                    FieldKind::Date => parse_iso(text)?.to_string(),
                    FieldKind::Text => text.to_owned(),
                };
                self.put_user(hash, field, text, Some(&value), &now)?;
            }
        }
        log::info!(
            "edit {}: {field} {}",
            short(hash),
            match input.map(str::trim) {
                None => "back to what was read",
                Some("") => "marked not on the document",
                Some(_) => "entered",
            }
        );
        self.refresh_concerns(hash)?;
        self.facts(hash)
    }

    /// The user's own transaction table: `Some(rows)` replaces the rows shown (the rows read
    /// stay on record), `None` goes back to the rows as read.
    pub fn save_transactions(
        &mut self,
        hash: &FileHash,
        rows: Option<&[TxnInput]>,
    ) -> Result<Vec<TxnRecord>, VaultError> {
        let doc = self.document(hash)?.ok_or(VaultError::UnknownFile(*hash))?;
        if self.packs.schema(doc.what()).table.is_none() {
            return Err(VaultError::Invalid(format!(
                "{} has no transaction table",
                doc.doc_type.label()
            )));
        }
        let h = hash.to_hex();
        let read_rows = self.read_transactions(hash)?;
        let now = Utc::now().to_rfc3339();
        let cur = doc.currency.as_deref();
        let money = |s: &Option<String>| -> Result<Option<String>, VaultError> {
            match s.as_deref().map(str::trim) {
                None | Some("") => Ok(None),
                Some(t) => parse_money(t, cur).map(Some),
            }
        };
        let mut parsed = Vec::new();
        if let Some(rows) = rows {
            for (i, r) in rows.iter().enumerate() {
                let date = parse_iso(&r.date)
                    .map_err(|_| VaultError::Invalid(format!("Row {}: enter a date", i + 1)))?;
                let (debit, credit, balance) =
                    (money(&r.debit)?, money(&r.credit)?, money(&r.balance)?);
                let description = r.description.trim().to_owned();
                let orig = r
                    .from_seq
                    .and_then(|s| read_rows.iter().find(|t| t.seq == s));
                let unchanged = orig.is_some_and(|o| {
                    o.date == date
                        && o.description == description
                        && same_value(&o.debit, &debit)
                        && same_value(&o.credit, &credit)
                        && same_value(&o.balance, &balance)
                });
                parsed.push(TxnRecord {
                    seq: u32::try_from(i).unwrap_or(u32::MAX),
                    read_seq: orig.map(|o| o.seq),
                    source: if unchanged { "read" } else { "user" }.to_owned(),
                    date,
                    date_printed: match orig {
                        Some(o) if unchanged => o.date_printed.clone(),
                        _ => date.to_string(),
                    },
                    description,
                    debit,
                    credit,
                    balance,
                    page: orig.map(|o| o.page).unwrap_or(0),
                    line: orig.map(|o| o.line).unwrap_or(0),
                });
            }
        }
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM user_transactions WHERE hash = ?1", [&h])?;
        tx.execute("DELETE FROM user_tables WHERE hash = ?1", [&h])?;
        if rows.is_some() {
            tx.execute(
                "INSERT INTO user_tables (hash, created_at) VALUES (?1, ?2)",
                params![h, now],
            )?;
            for t in &parsed {
                tx.execute(
                    "INSERT INTO user_transactions (hash, seq, read_seq, date, date_printed,
                         description, debit, credit, balance, source, page, line)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        h,
                        t.seq,
                        t.read_seq,
                        t.date.to_string(),
                        t.date_printed,
                        t.description,
                        t.debit,
                        t.credit,
                        t.balance,
                        t.source,
                        t.page,
                        t.line
                    ],
                )?;
            }
        }
        tx.commit()?;
        log::info!(
            "edit {}: transactions {}",
            short(hash),
            match rows {
                None => "back to the rows as read".to_owned(),
                Some(_) => format!(
                    "saved: {} row(s), {} changed or added by the user",
                    parsed.len(),
                    parsed.iter().filter(|t| t.source == "user").count()
                ),
            }
        );
        self.refresh_concerns(hash)?;
        self.transactions(hash)
    }

    /// After an edit, concerns from the arithmetic follow the values now shown.
    fn refresh_concerns(&self, hash: &FileHash) -> Result<(), VaultError> {
        let Some(doc) = self.document(hash)? else {
            return Ok(());
        };
        if doc.status == DocStatus::Confirmed {
            return Ok(());
        }
        let stored: Vec<String> = self
            .db
            .prepare("SELECT detail FROM checks WHERE hash = ?1 AND ok = 0")?
            .query_map([hash.to_hex()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut concerns: Vec<String> = doc
            .concerns
            .into_iter()
            .filter(|c| !stored.contains(c))
            .collect();
        concerns.extend(
            self.checks(hash)?
                .into_iter()
                .filter(|c| !c.ok)
                .map(|c| c.detail),
        );
        self.db.execute(
            "UPDATE documents SET concerns = ?2 WHERE hash = ?1",
            params![
                hash.to_hex(),
                serde_json::to_string(&concerns).unwrap_or_default()
            ],
        )?;
        Ok(())
    }

    pub fn document(&self, hash: &FileHash) -> Result<Option<DocRecord>, VaultError> {
        self.query_docs("WHERE hash = ?1", &[&hash.to_hex()])
            .map(|mut v| v.pop())
    }

    pub fn documents(&self) -> Result<Vec<DocRecord>, VaultError> {
        self.query_docs("", &[])
    }

    fn query_docs(
        &self,
        filter: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<DocRecord>, VaultError> {
        let sql = format!(
            "SELECT hash, status, doc_type, reasons, concerns, institution, account_last4,
                 account_kind, jurisdiction, currency, period_from, period_to, pages, engine,
                 read_at, confirmed_at, kind, summary, issued, pack
             FROM documents {filter} ORDER BY read_at, hash"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(args, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, i64>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, String>(14)?,
                r.get::<_, Option<String>>(15)?,
                (
                    r.get::<_, Option<String>>(16)?,
                    r.get::<_, Option<String>>(17)?,
                    r.get::<_, Option<String>>(18)?,
                    r.get::<_, Option<String>>(19)?,
                ),
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (h, st, ty, rs, cs, inst, l4, kind, jur, cur, pf, pt, pages, eng, at, conf, extra) =
                row?;
            let (what, summary, issued, pack) = extra;
            let date = |s: Option<String>| s.and_then(|s| s.parse::<NaiveDate>().ok());
            out.push(DocRecord {
                hash: parse_hash(&h)?,
                status: DocStatus::from_db(&st),
                doc_type: DocumentType::from_id(&ty),
                reasons: serde_json::from_str(&rs).unwrap_or_default(),
                concerns: serde_json::from_str(&cs).unwrap_or_default(),
                institution: inst,
                account_last4: l4,
                account_kind: kind.map(|k| AccountKind::from_id(&k)),
                jurisdiction: jur.and_then(|j| Jurisdiction::from_id(&j)),
                currency: cur,
                period: date(pf).zip(date(pt)),
                pages: u32::try_from(pages).unwrap_or(0),
                engine: eng,
                read_at: at,
                confirmed_at: conf,
                kind: what,
                summary,
                issued: date(issued),
                pack,
                year: None,
            });
            let d = out.last_mut().expect("just pushed");
            // The year a document is about: the date its pack type names (the period's end by
            // default; Form 16 is filed under the year it covers, not the June it is issued).
            let def = self.packs.type_def(d.what());
            let at = match def.map(|t| t.period_from.as_str()) {
                // A document about a whole year is never filed by the day it was issued or
                // downloaded: without its year it waits for the user.
                _ if def.is_some_and(|t| t.year_by_name) => d.period.map(|p| p.1),
                // Not about any year (a passport): never filed under one.
                Some("none") => None,
                Some("issued") => d.issued.or(d.period.map(|p| p.1)),
                Some("period.start") => d.period.map(|p| p.0).or(d.issued),
                _ => d.period.map(|p| p.1).or(d.issued),
            };
            d.year = d
                .jurisdiction
                .or(d.doc_type.jurisdiction())
                .zip(at)
                .and_then(|(j, at)| self.packs.tax_year(j, at));
        }
        Ok(out)
    }

    /// Facts as shown: what was read, with what the user entered or changed laid over it.
    pub fn facts(&self, hash: &FileHash) -> Result<Vec<FactRecord>, VaultError> {
        let kind = self.stored_kind(hash)?;
        let read = self.read_facts(hash)?;
        let mut user = self.user_facts(hash)?;
        let mut out = Vec::new();
        for mut f in read {
            match user.remove(&f.field) {
                None => out.push(f),
                // The user's answer is what was read: confirmed.
                Some(u)
                    if !u.printed.is_empty()
                        && (same_value(&u.value, &f.value) || u.printed == f.printed) =>
                {
                    f.confirmed = true;
                    out.push(f);
                }
                Some(u) => out.push(FactRecord {
                    label: f.label.clone(),
                    field: f.field.clone(),
                    printed: u.printed,
                    value: u.value,
                    page: None,
                    line: None,
                    bbox: None,
                    engine: "user".to_owned(),
                    created_at: u.created_at,
                    confirmed: true,
                    source: "user".to_owned(),
                    read_printed: Some(f.printed),
                }),
            }
        }
        for (field, u) in user {
            out.push(FactRecord {
                label: self.field_label(kind, &field),
                field,
                printed: u.printed,
                value: u.value,
                page: None,
                line: None,
                bbox: None,
                engine: "user".to_owned(),
                created_at: u.created_at,
                confirmed: true,
                source: "user".to_owned(),
                read_printed: None,
            });
        }
        Ok(out)
    }

    fn read_facts(&self, hash: &FileHash) -> Result<Vec<FactRecord>, VaultError> {
        let kind = self.stored_kind(hash)?;
        let mut stmt = self.db.prepare(
            "SELECT field, printed, value, page, line, x0, top, x1, bottom, engine, created_at,
                 confirmed
             FROM facts WHERE hash = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([hash.to_hex()], |r| {
            let bbox = match (
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, Option<f64>>(6)?,
                r.get::<_, Option<f64>>(7)?,
                r.get::<_, Option<f64>>(8)?,
            ) {
                (Some(a), Some(b), Some(c), Some(d)) => {
                    Some([a as f32, b as f32, c as f32, d as f32])
                }
                _ => None,
            };
            let field: String = r.get(0)?;
            Ok(FactRecord {
                label: self.field_label(kind, &field),
                field,
                printed: r.get(1)?,
                value: r.get(2)?,
                page: r
                    .get::<_, Option<i64>>(3)?
                    .and_then(|p| u32::try_from(p).ok()),
                line: r
                    .get::<_, Option<i64>>(4)?
                    .and_then(|p| u32::try_from(p).ok()),
                bbox,
                engine: r.get(9)?,
                created_at: r.get(10)?,
                confirmed: r.get(11)?,
                source: "read".to_owned(),
                read_printed: None,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Transactions as shown: the user's table if they edited it, else the rows as read.
    pub fn transactions(&self, hash: &FileHash) -> Result<Vec<TxnRecord>, VaultError> {
        if !self.transactions_edited(hash)? {
            return self.read_transactions(hash);
        }
        let mut stmt = self.db.prepare(
            "SELECT seq, read_seq, source, date, date_printed, description, debit, credit,
                 balance, page, line
             FROM user_transactions WHERE hash = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([hash.to_hex()], |r| {
            Ok(TxnRecord {
                seq: u32::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
                read_seq: r
                    .get::<_, Option<i64>>(1)?
                    .and_then(|s| u32::try_from(s).ok()),
                source: r.get(2)?,
                date: r.get::<_, String>(3)?.parse().unwrap_or(NaiveDate::MIN),
                date_printed: r.get(4)?,
                description: r.get(5)?,
                debit: r.get(6)?,
                credit: r.get(7)?,
                balance: r.get(8)?,
                page: u32::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
                line: u32::try_from(r.get::<_, i64>(10)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The user saved their own table for this document.
    pub fn transactions_edited(&self, hash: &FileHash) -> Result<bool, VaultError> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM user_tables WHERE hash = ?1",
                [hash.to_hex()],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// The rows as the reader read them.
    pub fn read_transactions(&self, hash: &FileHash) -> Result<Vec<TxnRecord>, VaultError> {
        let mut stmt = self.db.prepare(
            "SELECT seq, date, date_printed, description, debit, credit, balance, page, line
             FROM transactions WHERE hash = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([hash.to_hex()], |r| {
            let seq = u32::try_from(r.get::<_, i64>(0)?).unwrap_or(0);
            Ok(TxnRecord {
                seq,
                read_seq: Some(seq),
                source: "read".to_owned(),
                date: r.get::<_, String>(1)?.parse().unwrap_or(NaiveDate::MIN),
                date_printed: r.get(2)?,
                description: r.get(3)?,
                debit: r.get(4)?,
                credit: r.get(5)?,
                balance: r.get(6)?,
                page: u32::try_from(r.get::<_, i64>(7)?).unwrap_or(0),
                line: u32::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The arithmetic on the values as shown (the user's, where they entered any), done in
    /// code. Documents without a table keep the checks made when read.
    pub fn checks(&self, hash: &FileHash) -> Result<Vec<CheckRecord>, VaultError> {
        if !crate::DOCUMENT_CHECKS {
            return Ok(Vec::new());
        }
        let doc = self.document(hash)?;
        if let Some(doc) = doc.filter(|d| self.packs.schema(d.what()).table.is_some()) {
            let dec = |s: Option<String>| s.and_then(|v| v.parse::<rust_decimal::Decimal>().ok());
            let values = StatementValues {
                opening: dec(self.fact_value(hash, "opening_balance")?),
                closing: dec(self.fact_value(hash, "closing_balance")?),
                total_debits: dec(self.fact_value(hash, "total_debits")?),
                total_credits: dec(self.fact_value(hash, "total_credits")?),
            };
            let rows: Vec<CheckRow> = self
                .transactions(hash)?
                .into_iter()
                .map(|t| CheckRow {
                    debit: dec(t.debit),
                    credit: dec(t.credit),
                    balance: dec(t.balance),
                    label: if t.page > 0 {
                        format!("{} (page {})", t.date_printed, t.page)
                    } else {
                        format!("{} (your row)", t.date_printed)
                    },
                })
                .collect();
            let indian = doc.currency.as_deref() == Some("INR");
            return Ok(read::balance_checks(&values, &rows, indian)
                .into_iter()
                .map(|c| CheckRecord {
                    name: c.name,
                    ok: c.ok,
                    detail: c.detail,
                })
                .collect());
        }
        let mut stmt = self
            .db
            .prepare("SELECT name, ok, detail FROM checks WHERE hash = ?1 ORDER BY rowid")?;
        let rows = stmt.query_map([hash.to_hex()], |r| {
            Ok(CheckRecord {
                name: r.get(0)?,
                ok: r.get(1)?,
                detail: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Everything that goes if `hash` is removed: for an unlocked copy, its locked original too;
    /// for an archive, files that came only from it.
    pub fn removal_set(&self, hash: &FileHash) -> Result<Vec<FileHash>, VaultError> {
        let entry = self.file(hash)?.ok_or(VaultError::UnknownFile(*hash))?;
        let mut set: BTreeSet<FileHash> = BTreeSet::new();
        set.insert(*hash);
        for d in &entry.derived_from {
            if d.kind == crate::vault::DerivationKind::Unlocked {
                set.insert(d.parent);
            }
        }
        loop {
            let mut grew = false;
            for h in set.clone() {
                for child in self.children_of(&h)? {
                    if set.contains(&child) {
                        continue;
                    }
                    let parents = self.parents_of(&child)?;
                    if parents.iter().all(|p| set.contains(p)) {
                        set.insert(child);
                        grew = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }
        Ok(set.into_iter().collect())
    }

    /// Remove `hash` and what goes with it ([`Vault::removal_set`]). Each stored file is handed
    /// to `dispose(path, name)` (e.g. move to the system Trash) before its records are deleted.
    pub fn remove(
        &mut self,
        hash: &FileHash,
        dispose: &mut dyn FnMut(&Path, &str) -> std::io::Result<()>,
    ) -> Result<Vec<FileHash>, VaultError> {
        let set = self.removal_set(hash)?;
        for h in &set {
            let name = self
                .file(h)?
                .and_then(|f| f.names.first().cloned())
                .unwrap_or_else(|| h.to_hex());
            let path = self.store().path_of(h);
            if path.exists() {
                dispose(&path, &name)?;
            }
        }
        let tx = self.db.transaction()?;
        for h in &set {
            purge(&tx, h)?;
        }
        tx.commit()?;
        log::info!(
            "removed {} file(s): {}",
            set.len(),
            set.iter().map(short).collect::<Vec<_>>().join(", ")
        );
        Ok(set)
    }

    /// Undo an add: delete every file not in `keep` (what the vault held before) with all its
    /// records, and its stored bytes. Files that were already there are untouched, even when the
    /// add linked them to something new. Returns how many files were taken back.
    pub fn take_back(
        &mut self,
        keep: &std::collections::HashSet<FileHash>,
    ) -> Result<usize, VaultError> {
        let added: Vec<FileHash> = self
            .files()?
            .into_iter()
            .map(|f| f.hash)
            .filter(|h| !keep.contains(h))
            .collect();
        let tx = self.db.transaction()?;
        for h in &added {
            purge(&tx, h)?;
        }
        tx.commit()?;
        for h in &added {
            let path = self.store().path_of(h);
            if path.exists() {
                // Stored files are read-only, and Windows won't delete one that is.
                #[cfg(windows)]
                {
                    let mut p = std::fs::metadata(&path)?.permissions();
                    #[allow(clippy::permissions_set_readonly_false)] // Windows only: no such risk.
                    p.set_readonly(false);
                    std::fs::set_permissions(&path, p)?;
                }
                std::fs::remove_file(path)?;
            }
        }
        log::info!("took back {} file(s) from an add", added.len());
        Ok(added.len())
    }

    /// Rows anywhere in the vault still keyed to `hash` (0 after [`Vault::remove`]).
    pub fn leftovers(&self, hash: &FileHash) -> Result<usize, VaultError> {
        let h = hash.to_hex();
        let mut n = 0usize;
        for table in [
            "page_text",
            "chunks",
            "indexed",
            "facts",
            "transactions",
            "checks",
            "user_facts",
            "user_transactions",
            "user_tables",
            "confirmations",
            "documents",
            "file_status",
            "file_names",
            "files",
        ] {
            let c: i64 = self.db.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE hash = ?1"),
                [&h],
                |r| r.get(0),
            )?;
            n += c as usize;
        }
        let fts: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM chunks_fts WHERE rowid NOT IN (SELECT id FROM chunks)",
            [],
            |r| r.get(0),
        )?;
        Ok(n + fts as usize)
    }

    fn children_of(&self, h: &FileHash) -> Result<Vec<FileHash>, VaultError> {
        self.hashes(
            "SELECT DISTINCT child FROM derivations WHERE parent = ?1",
            h,
        )
    }

    fn parents_of(&self, h: &FileHash) -> Result<Vec<FileHash>, VaultError> {
        self.hashes(
            "SELECT DISTINCT parent FROM derivations WHERE child = ?1",
            h,
        )
    }

    fn hashes(&self, sql: &str, h: &FileHash) -> Result<Vec<FileHash>, VaultError> {
        let mut stmt = self.db.prepare(sql)?;
        let rows: Vec<String> = stmt
            .query_map([h.to_hex()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        rows.iter().map(|s| parse_hash(s)).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Organised views (computed from stored dates, in code)

/// An account seen across documents of a type a pack groups into accounts.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSummary {
    /// The pack that groups these documents into an account.
    pub pack: String,
    pub key: String,
    pub institution: String,
    pub last4: Option<String>,
    pub kind: Option<AccountKind>,
    pub jurisdiction: Option<Jurisdiction>,
    pub statements: usize,
    pub first: Option<NaiveDate>,
    pub last: Option<NaiveDate>,
    pub documents: Vec<FileHash>,
}

/// An issuer (bank, employer, hospital…) and the documents it sent.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuerSummary {
    pub key: String,
    pub name: String,
    pub documents: Vec<FileHash>,
}

/// Where one statement's closing balance differs from the next one's opening balance.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Break {
    pub account: String,
    pub earlier: FileHash,
    pub later: FileHash,
    pub detail: String,
}

pub fn account_key(institution: &str, last4: Option<&str>) -> String {
    let inst: String = institution
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    format!("{inst}:{}", last4.unwrap_or("-"))
}

fn account_label(institution: &str, last4: Option<&str>) -> String {
    match last4 {
        Some(l) => format!("{institution} \u{2022}\u{2022}{l}"),
        None => institution.to_owned(),
    }
}

impl Vault {
    /// Accounts: documents of types a pack groups into accounts, by issuer and account number.
    /// Without such a pack there are none (see [`Vault::issuers`]).
    pub fn accounts(&self) -> Result<Vec<AccountSummary>, VaultError> {
        let mut by: BTreeMap<String, AccountSummary> = BTreeMap::new();
        for d in self.documents()? {
            let Some(pack) = self.packs.account_pack(d.what()).map(str::to_owned) else {
                continue;
            };
            let Some(inst) = d.institution.as_deref() else {
                continue;
            };
            let key = account_key(inst, d.account_last4.as_deref());
            let a = by.entry(key.clone()).or_insert_with(|| AccountSummary {
                pack,
                key,
                institution: inst.to_owned(),
                last4: d.account_last4.clone(),
                kind: d.account_kind,
                jurisdiction: d.jurisdiction,
                statements: 0,
                first: None,
                last: None,
                documents: Vec::new(),
            });
            a.statements += 1;
            a.documents.push(d.hash);
            if let Some((from, to)) = d.period {
                a.first = Some(a.first.map_or(from, |f| f.min(from)));
                a.last = Some(a.last.map_or(to, |l| l.max(to)));
            }
        }
        Ok(by.into_values().collect())
    }

    /// Who sent what: every document that names its issuer, grouped by issuer. Generic (no pack).
    pub fn issuers(&self) -> Result<Vec<IssuerSummary>, VaultError> {
        let mut by: BTreeMap<String, IssuerSummary> = BTreeMap::new();
        for d in self.documents()? {
            let Some(name) = d.institution.as_deref() else {
                continue;
            };
            let key = account_key(name, None);
            by.entry(key.clone())
                .or_insert_with(|| IssuerSummary {
                    key,
                    name: name.to_owned(),
                    documents: Vec::new(),
                })
                .documents
                .push(d.hash);
        }
        Ok(by.into_values().collect())
    }

    /// Closing balance of one statement against the opening balance of the next (same account).
    pub fn breaks(&self) -> Result<Vec<Break>, VaultError> {
        let docs = self.documents()?;
        let mut out = Vec::new();
        for a in self.accounts()? {
            let mut list: Vec<&DocRecord> = docs
                .iter()
                .filter(|d| a.documents.contains(&d.hash) && d.period.is_some())
                .collect();
            list.sort_by_key(|d| d.period.map(|p| p.0));
            for w in list.windows(2) {
                let (prev, next) = (w[0], w[1]);
                let close = self.fact_value(&prev.hash, "closing_balance")?;
                let open = self.fact_value(&next.hash, "opening_balance")?;
                if let (Some(c), Some(o)) = (close, open) {
                    if c != o {
                        out.push(Break {
                            account: account_label(&a.institution, a.last4.as_deref()),
                            earlier: prev.hash,
                            later: next.hash,
                            detail: format!(
                                "Closing balance {c} on the statement ending {} is not the opening balance {o} of the next one",
                                prev.period.map(|p| p.1.to_string()).unwrap_or_default()
                            ),
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    /// A field's value as shown: the user's, else what was read.
    pub(crate) fn fact_value(
        &self,
        h: &FileHash,
        field: &str,
    ) -> Result<Option<String>, VaultError> {
        let user: Option<Option<String>> = self
            .db
            .query_row(
                "SELECT value FROM user_facts WHERE hash = ?1 AND field = ?2",
                params![h.to_hex(), field],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(v) = user {
            return Ok(v);
        }
        Ok(self
            .db
            .query_row(
                "SELECT value FROM facts WHERE hash = ?1 AND field = ?2 LIMIT 1",
                params![h.to_hex(), field],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }
}

pub(crate) const SCHEMA_V3: &str = "
    CREATE TABLE documents (
        hash          TEXT PRIMARY KEY REFERENCES files(hash),
        status        TEXT NOT NULL,
        doc_type      TEXT NOT NULL,
        reasons       TEXT NOT NULL,
        concerns      TEXT NOT NULL,
        institution   TEXT,
        account_last4 TEXT,
        account_kind  TEXT,
        jurisdiction  TEXT,
        currency      TEXT,
        period_from   TEXT,
        period_to     TEXT,
        pages         INTEGER NOT NULL,
        heading_key   TEXT,
        engine        TEXT NOT NULL,
        read_at       TEXT NOT NULL,
        confirmed_at  TEXT
    );
    CREATE INDEX documents_heading ON documents(heading_key);
    CREATE TABLE facts (
        id         INTEGER PRIMARY KEY,
        hash       TEXT NOT NULL REFERENCES files(hash),
        field      TEXT NOT NULL,
        printed    TEXT NOT NULL,
        value      TEXT,
        currency   TEXT,
        page       INTEGER,
        line       INTEGER,
        x0 REAL, top REAL, x1 REAL, bottom REAL,
        engine     TEXT NOT NULL,
        created_at TEXT NOT NULL,
        confirmed  INTEGER NOT NULL
    );
    CREATE INDEX facts_hash ON facts(hash, field);
    CREATE TABLE transactions (
        hash         TEXT NOT NULL REFERENCES files(hash),
        seq          INTEGER NOT NULL,
        date         TEXT NOT NULL,
        date_printed TEXT NOT NULL,
        description  TEXT NOT NULL,
        debit        TEXT,
        credit       TEXT,
        balance      TEXT,
        page         INTEGER NOT NULL,
        line         INTEGER NOT NULL,
        PRIMARY KEY (hash, seq)
    );
    CREATE TABLE checks (
        hash   TEXT NOT NULL REFERENCES files(hash),
        name   TEXT NOT NULL,
        ok     INTEGER NOT NULL,
        detail TEXT NOT NULL
    );
    CREATE TABLE sort_examples (
        key         TEXT PRIMARY KEY,
        doc_type    TEXT NOT NULL,
        institution TEXT,
        created_at  TEXT NOT NULL
    );
";

/// What the user entered, confirmed or removed (empty `printed`, no value) for one field.
#[derive(Clone, Debug)]
struct UserFact {
    printed: String,
    value: Option<String>,
    created_at: String,
}

/// Equal as text, or as numbers ("20000.00" read, "20000" typed).
fn same_value(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => {
            x == y
                || matches!(
                    (x.parse::<rust_decimal::Decimal>(), y.parse::<rust_decimal::Decimal>()),
                    (Ok(p), Ok(q)) if p == q
                )
        }
        (None, None) => true,
        _ => false,
    }
}

/// An amount the user typed, as a plain decimal string.
fn parse_money(text: &str, currency: Option<&str>) -> Result<String, VaultError> {
    let cur = currency
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| "XXX".parse().expect("XXX is ISO 4217 'no currency'"));
    Amount::parse(text, cur)
        .map(|a| a.value.normalize().to_string())
        .map_err(|_| VaultError::Invalid(format!("\u{201c}{text}\u{201d} is not an amount")))
}

fn parse_iso(text: &str) -> Result<NaiveDate, VaultError> {
    text.trim()
        .parse::<NaiveDate>()
        .map_err(|_| VaultError::Invalid(format!("\u{201c}{text}\u{201d} is not a date")))
}

/// What the user said and entered, kept apart from what was read so a re-read never overwrites
/// it. Existing confirmations are carried over.
pub(crate) const SCHEMA_V6: &str = "
    CREATE TABLE page_text (
        hash  TEXT NOT NULL,
        page  INTEGER NOT NULL,
        text  TEXT NOT NULL,
        PRIMARY KEY (hash, page)
    );
    CREATE TABLE chunks (
        id      INTEGER PRIMARY KEY,
        hash    TEXT NOT NULL,
        seq     INTEGER NOT NULL,
        page    INTEGER NOT NULL,
        text    TEXT NOT NULL,
        vector  BLOB
    );
    CREATE INDEX chunks_hash ON chunks(hash);
    CREATE VIRTUAL TABLE chunks_fts USING fts5(text, content='chunks', content_rowid='id');
    ALTER TABLE documents ADD COLUMN pack TEXT;
    CREATE TABLE indexed (
        hash     TEXT PRIMARY KEY,
        read_at  TEXT NOT NULL,
        model    TEXT
    );
";

pub(crate) const SCHEMA_V5: &str = "
    ALTER TABLE documents ADD COLUMN kind TEXT;
    ALTER TABLE documents ADD COLUMN summary TEXT;
    ALTER TABLE documents ADD COLUMN issued TEXT;
    ALTER TABLE documents ADD COLUMN meta TEXT;
";

pub(crate) const SCHEMA_V4: &str = "
    CREATE TABLE confirmations (
        hash         TEXT PRIMARY KEY REFERENCES files(hash),
        confirmed_at TEXT NOT NULL
    );
    CREATE TABLE user_facts (
        hash       TEXT NOT NULL REFERENCES files(hash),
        field      TEXT NOT NULL,
        printed    TEXT NOT NULL,
        value      TEXT,
        created_at TEXT NOT NULL,
        PRIMARY KEY (hash, field)
    );
    CREATE TABLE user_tables (
        hash       TEXT PRIMARY KEY REFERENCES files(hash),
        created_at TEXT NOT NULL
    );
    CREATE TABLE user_transactions (
        hash         TEXT NOT NULL REFERENCES files(hash),
        seq          INTEGER NOT NULL,
        read_seq     INTEGER,
        date         TEXT NOT NULL,
        date_printed TEXT NOT NULL,
        description  TEXT NOT NULL,
        debit        TEXT,
        credit       TEXT,
        balance      TEXT,
        source       TEXT NOT NULL,
        page         INTEGER NOT NULL,
        line         INTEGER NOT NULL,
        PRIMARY KEY (hash, seq)
    );
    INSERT INTO confirmations (hash, confirmed_at)
        SELECT hash, confirmed_at FROM documents WHERE confirmed_at IS NOT NULL;
    INSERT INTO user_facts (hash, field, printed, value, created_at)
        SELECT hash, 'doc_type', doc_type, doc_type, confirmed_at FROM documents
        WHERE confirmed_at IS NOT NULL;
    INSERT INTO user_facts (hash, field, printed, value, created_at)
        SELECT hash, 'institution', institution, institution, confirmed_at FROM documents
        WHERE confirmed_at IS NOT NULL AND institution IS NOT NULL;
    INSERT INTO user_facts (hash, field, printed, value, created_at)
        SELECT hash, 'account_last4', account_last4, account_last4, confirmed_at FROM documents
        WHERE confirmed_at IS NOT NULL AND account_last4 IS NOT NULL;
    INSERT INTO user_facts (hash, field, printed, value, created_at)
        SELECT hash, 'jurisdiction', jurisdiction, jurisdiction, confirmed_at FROM documents
        WHERE confirmed_at IS NOT NULL AND jurisdiction IS NOT NULL;
    INSERT INTO user_facts (hash, field, printed, value, created_at)
        SELECT hash, 'period', period_from || ' to ' || period_to,
               period_from || ' to ' || period_to, confirmed_at FROM documents
        WHERE confirmed_at IS NOT NULL AND period_from IS NOT NULL AND period_to IS NOT NULL;
    DELETE FROM facts WHERE engine = 'user';
";

pub(crate) fn parse_hash(h: &str) -> Result<FileHash, VaultError> {
    h.parse()
        .map_err(|_| crate::vault::corrupt(format!("bad hash {h}")))
}

fn short(h: &FileHash) -> String {
    h.to_hex()[..12].to_owned()
}

/// Delete every record keyed to `hash`: what was read from it, its search index and the file's
/// own entries. The stored bytes are the caller's to dispose of.
fn purge(tx: &rusqlite::Transaction<'_>, hash: &FileHash) -> Result<(), VaultError> {
    let h = hash.to_hex();
    for sql in [
        "INSERT INTO chunks_fts(chunks_fts, rowid, text)
           SELECT 'delete', id, text FROM chunks WHERE hash = ?1",
        "DELETE FROM chunks WHERE hash = ?1",
        "DELETE FROM indexed WHERE hash = ?1",
        "DELETE FROM page_text WHERE hash = ?1",
        "DELETE FROM facts WHERE hash = ?1",
        "DELETE FROM transactions WHERE hash = ?1",
        "DELETE FROM checks WHERE hash = ?1",
        "DELETE FROM user_facts WHERE hash = ?1",
        "DELETE FROM user_transactions WHERE hash = ?1",
        "DELETE FROM user_tables WHERE hash = ?1",
        "DELETE FROM confirmations WHERE hash = ?1",
        "DELETE FROM documents WHERE hash = ?1",
        "DELETE FROM file_status WHERE hash = ?1",
        "DELETE FROM derivations WHERE child = ?1 OR parent = ?1",
        "DELETE FROM file_names WHERE hash = ?1",
        "DELETE FROM files WHERE hash = ?1",
    ] {
        tx.execute(sql, [&h])?;
    }
    Ok(())
}
