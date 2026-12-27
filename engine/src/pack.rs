//! Packs: domain knowledge as configuration. The engine knows the pack *format* (this file) and a
//! fixed set of operators; it never knows a domain. Without a pack a document is described
//! generically, grouped by its own date and by who issued it, and gets no tax year.
//!
//! Layers (see `docs/packs.md`):
//! - a **domain** pack (`finance`) fixes the shared vocabulary: categories, groups, shared fields,
//!   abstract document types. It is never loaded on its own;
//! - an **implementation** (`finance-india`) extends a domain and makes it concrete for one
//!   place: real document types, periods, expectations, figures, export, law notes;
//! - an **add-on** extends an implementation. It may add, never remove.
//!
//! A pack is a plain folder of YAML and Markdown files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::model::{DocumentType, Kind};
use crate::schema::{self, DocSchema, FieldKind, FieldSpec};
use crate::taxyear::{Jurisdiction, TaxYear};

/// The pack format version this engine reads.
pub const ENGINE_FORMAT: u32 = 1;

/// The operators the engine implements. A pack naming any other is refused.
pub const EXPECTATION_OPERATORS: [&str; 3] = ["coverage", "one-per-period", "each-interval"];
pub const FIGURE_OPERATORS: [&str; 2] = ["sum-field", "sum-rows"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PackKind {
    Domain,
    Implementation,
    AddOn,
}

/// `pack.yaml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub kind: PackKind,
    #[serde(default)]
    pub extends: Option<String>,
    pub name: String,
    /// ISO country code, for implementations and add-ons.
    #[serde(default)]
    pub country: Option<String>,
    pub version: String,
    /// The pack format version it needs.
    pub format: u32,
    pub summary: String,
    pub signer: String,
}

impl Manifest {
    /// "id version", recorded on every fact the pack reads.
    pub fn stamp(&self) -> String {
        format!("{} {}", self.id, self.version)
    }
}

/// `periods.yaml`: how documents are bucketed in time.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeriodsDef {
    /// `yearly`.
    pub kind: String,
    /// The jurisdiction whose years these are (an ISO country code).
    pub jurisdiction: String,
    /// The first day of each year, as month-day (`04-01`).
    pub starts: String,
    /// Labels, by the dates the years start.
    #[serde(default)]
    pub names: Vec<PeriodName>,
    /// How documents name a year in words ("Financial Year 2024-25", "Assessment Year
    /// 2025-26"), for types with `year_by_name`.
    #[serde(default)]
    pub printed: Vec<PrintedYear>,
    #[serde(default)]
    pub law: Vec<String>,
}

/// Words that name a year with a year range after them (`2024-25`) or, where years are calendar
/// years, with a single year right after or before them ("Tax year 2024", "2024 Form 1099").
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintedYear {
    /// Lowercase words, matched as printed before the years ("financial year", "fy").
    pub words: Vec<String>,
    /// The year meant, relative to the range's first year: an assessment year names the year
    /// after the one it assesses (-1).
    #[serde(default)]
    pub offset: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeriodName {
    #[serde(default)]
    pub from: Option<NaiveDate>,
    #[serde(default)]
    pub until: Option<NaiveDate>,
    /// `{start}`, `{end}`, `{next}` are years; `:yy` gives two digits.
    pub label: String,
    #[serde(default)]
    pub long: Option<String>,
}

/// `categories.yaml`: the sections inside each period.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryDef {
    pub id: String,
    pub label: String,
    /// One line; also tells the reading model what belongs here.
    pub about: String,
}

/// The category every pack has, last: documents no type places elsewhere.
pub const OTHER_CATEGORY: &str = "other";

/// `groups.yaml`: things many documents over time are about (an account, an employer…).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupDef {
    pub id: String,
    pub label: String,
    /// The values that tell one member from another (`issuer` or a field id).
    pub key: Vec<String>,
    /// How a member is shown, from its key values.
    pub title: String,
}

/// A field: in `fields.yaml`, or inline in a type.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldDef {
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
}

/// A type's field: a shared field's id, or a field defined in place.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum FieldRef {
    Id(String),
    Def(FieldDef),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recognise {
    #[serde(default)]
    about: Option<String>,
    #[serde(default)]
    words: Vec<String>,
    /// The names an official form prints as its own title.
    #[serde(default)]
    titles: Vec<String>,
}

/// How the reading model reads a type (`read:` in a type's YAML). Without it, a type is read with
/// every shared list.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ReadSpec {
    /// Which shared lists to ask for, of [`SHARED_LISTS`]. Absent: all of them.
    #[serde(default)]
    pub shared: Option<Vec<String>>,
    /// What a page of this type can be; the model says which, page by page.
    #[serde(default)]
    pub page_kinds: Vec<PageKind>,
    /// Lists of rows this type holds, each with its own columns and ceiling. What is read is kept
    /// as a table titled `title`.
    #[serde(default)]
    pub lists: Vec<ListDef>,
    /// The page kinds the type's labelled values come from (a passport's: its bio page). Absent:
    /// any page.
    #[serde(default)]
    pub values_from: Vec<String>,
}

/// The shared lists any type may ask for: named people, labelled reference numbers, other
/// labelled values, and tables as printed.
pub const SHARED_LISTS: [&str; 4] = ["people", "references", "fields", "tables"];

/// How a document of a type is drawn for the user (`view:` in a type's YAML): which picture, and
/// which fields play which part in it. Without one, the general page.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewSpec {
    /// One of [`VIEW_KINDS`].
    pub kind: String,
    /// The one value shown large.
    #[serde(default)]
    pub headline: Option<String>,
    /// A whole (gross pay), the parts taken out of it (tax), and what is left (net pay).
    #[serde(default)]
    pub whole: Option<String>,
    #[serde(default)]
    pub parts: Vec<String>,
    #[serde(default)]
    pub rest: Option<String>,
    /// Values set side by side, in order (income, taxable income, tax).
    #[serde(default)]
    pub steps: Vec<String>,
    /// Rows drawn one by one, from one of the type's own lists.
    #[serde(default)]
    pub rows: Option<ViewRows>,
    /// Rows that each last from a date to a date (visas), drawn as bars.
    #[serde(default)]
    pub spans: Option<ViewRows>,
    /// Where money came from and went (`transfer`), or the first and last day (`validity`,
    /// `passport`). `validity` uses the document's own period for one not named.
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    /// Or whom: the roles people are given on the document ("remitter", "beneficiary").
    #[serde(default, alias = "from_people")]
    pub from_people: Vec<String>,
    #[serde(default, alias = "to_people")]
    pub to_people: Vec<String>,
    /// The field naming the country the document is from, or `issuer`: for types that come from
    /// other countries than their pack's (a visa).
    #[serde(default)]
    pub country: Option<String>,
}

/// Which list the rows come from and what its columns mean. A type's YAML names ids; the app is
/// given the table's title and column labels ([`TypeDef::drawn`]), which is how rows are kept.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewRows {
    pub list: String,
    pub label: String,
    #[serde(default)]
    pub amount: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub gain: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
}

impl ViewRows {
    fn columns(&self) -> impl Iterator<Item = &String> {
        let optional = [
            &self.amount,
            &self.date,
            &self.side,
            &self.gain,
            &self.until,
            &self.country,
        ];
        std::iter::once(&self.label).chain(optional.into_iter().flatten())
    }
}

/// The pictures the app can draw.
pub const VIEW_KINDS: [&str; 9] = [
    "passport",
    "transfer",
    "validity",
    "statement",
    "payslip",
    "form",
    "tax-return",
    "brokerage",
    "general",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PageKind {
    pub id: String,
    pub about: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ListDef {
    pub id: String,
    /// The title the rows are kept under, as a table.
    pub title: String,
    /// What goes in the list, for the reading model.
    pub about: String,
    /// The most rows one page may give: above what a page holds, so a model that repeats itself
    /// is stopped.
    pub max: usize,
    pub columns: Vec<ColumnDef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ColumnDef {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub about: Option<String>,
    /// The only values allowed, when there is a fixed set.
    #[serde(default)]
    pub choices: Vec<String>,
}

/// A type as written in one pack's `types/*.yaml`, before the layers are merged.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawType {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default, rename = "abstract")]
    is_abstract: bool,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    recognise: Option<Recognise>,
    #[serde(default)]
    period_from: Option<String>,
    #[serde(default)]
    year_by_name: Option<bool>,
    #[serde(default)]
    fields: Vec<FieldRef>,
    /// Every country has this type (a bank statement): the type alone does not say where a
    /// document is from.
    #[serde(default)]
    any_country: Option<bool>,
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    read: Option<ReadSpec>,
    #[serde(default)]
    view: Option<ViewSpec>,
    #[serde(default)]
    law: Vec<String>,
}

/// A document type, with its layers merged.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeDef {
    pub id: String,
    pub label: String,
    pub jurisdiction: String,
    pub category: String,
    pub group: Option<String>,
    /// One line on what it is (for the reading model).
    pub about: Option<String>,
    /// Words that suggest this type (a hint for the reading model, not a rule).
    pub hints: Vec<String>,
    /// The names an official form prints as its own title: one of them heading the page settles
    /// the type (see [`crate::modelread::titled`]).
    pub titles: Vec<String>,
    /// Which date files it: `period.end`, `period.start` or `issued`.
    pub period_from: String,
    /// It covers one whole year and may name it instead of printing dates; the pack's
    /// `periods.printed` words say how.
    pub year_by_name: bool,
    /// Every country has this type; which one a document is from is read from the document.
    pub any_country: bool,
    /// Has a transaction table.
    pub table: bool,
    /// Documents of this type form accounts (they join the `account` group).
    pub account: bool,
    pub fields: Vec<FieldDef>,
    /// Name template.
    pub name: Option<String>,
    /// Told to the reading model when it reads this type.
    pub notes: Option<String>,
    /// How the reading model reads it: shared lists, page kinds, its own lists.
    pub read: ReadSpec,
    /// How it is drawn for the user.
    pub view: Option<ViewSpec>,
    pub law: Vec<String>,
    /// The pack that made it concrete, as "id version".
    pub origin: String,
}

impl TypeDef {
    /// Its view as the app draws it: rows by their table's title and column labels.
    pub fn drawn(&self) -> Option<ViewSpec> {
        let mut v = self.view.clone()?;
        let named = |r: ViewRows| {
            let list = self.read.lists.iter().find(|l| l.id == r.list)?;
            let label = |id: &String| {
                let c = list.columns.iter().find(|c| &c.id == id);
                c.map(|c| c.label.clone())
            };
            Some(ViewRows {
                list: list.title.clone(),
                label: label(&r.label)?,
                amount: r.amount.as_ref().and_then(label),
                date: r.date.as_ref().and_then(label),
                side: r.side.as_ref().and_then(label),
                gain: r.gain.as_ref().and_then(label),
                until: r.until.as_ref().and_then(label),
                country: r.country.as_ref().and_then(label),
            })
        };
        v.rows = v.rows.and_then(named);
        v.spans = v.spans.and_then(named);
        Some(v)
    }
}

/// `expectations.yaml`: what a period should contain.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Expectation {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    /// One of [`EXPECTATION_OPERATORS`].
    pub operator: String,
    /// The document type expected.
    #[serde(rename = "type")]
    pub doc_type: String,
    /// `period`, `issuer`, or a group id (`account`).
    pub per: String,
    /// Only expected where a document of this type exists in the period.
    #[serde(default)]
    pub when: Option<String>,
    /// For `each-interval`: `month`.
    #[serde(default)]
    pub every: Option<String>,
    #[serde(default)]
    pub law: Vec<String>,
    #[serde(default)]
    pub origin: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsDef {
    /// `credit` or `debit`.
    #[serde(default)]
    pub side: Option<String>,
    /// A row counts if its description contains one of these (any case).
    #[serde(default, rename = "match")]
    pub matches: Vec<String>,
}

/// A figure's `where`: keep documents whose field is one of these values.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WhereDef {
    pub field: String,
    #[serde(default)]
    pub is: Vec<String>,
}

/// `figures.yaml`: values computed in code.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FigureDef {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    /// One of [`FIGURE_OPERATORS`].
    pub operator: String,
    pub types: Vec<String>,
    /// For `sum-field`.
    #[serde(default)]
    pub field: Option<String>,
    /// For `sum-rows`.
    #[serde(default)]
    pub rows: Option<RowsDef>,
    /// `type` keeps document types apart (the default when there are several types).
    #[serde(default)]
    pub by: Option<String>,
    /// Only documents whose `field` reads as one of `is` (any case).
    #[serde(default, rename = "where")]
    pub filter: Option<WhereDef>,
    #[serde(default)]
    pub law: Vec<String>,
    #[serde(default)]
    pub origin: String,
}

/// `export.yaml`: how a period is exported.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportDef {
    pub folder: String,
    pub path: String,
    #[serde(default)]
    pub index: bool,
    #[serde(default)]
    pub figures: bool,
}

/// `reference.yaml`: cited values with the dates they apply.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceDef {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub law: Option<String>,
    pub values: Vec<BTreeMap<String, String>>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub origin: String,
}

/// `law/*.md`: the gist of a law, with its citation and where the exact text is.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LawNote {
    pub id: String,
    pub title: String,
    pub citation: String,
    /// The official text. Opened in the browser on request; never fetched by Pramanam.
    pub url: String,
    /// Words that make the note relevant to a question.
    #[serde(default)]
    pub words: Vec<String>,
    #[serde(default)]
    pub reviewed: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    /// The gist, in Markdown.
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub origin: String,
}

/// One pack folder as written.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Source {
    pack: Manifest,
    #[serde(default)]
    periods: Option<PeriodsDef>,
    #[serde(default)]
    categories: Vec<CategoryDef>,
    #[serde(default)]
    groups: Vec<GroupDef>,
    #[serde(default)]
    fields: Vec<FieldDef>,
    #[serde(default)]
    types: Vec<RawType>,
    #[serde(default)]
    expectations: Vec<Expectation>,
    #[serde(default)]
    figures: Vec<FigureDef>,
    #[serde(default)]
    export: Option<ExportDef>,
    #[serde(default)]
    reference: Vec<ReferenceDef>,
    #[serde(default)]
    law: Vec<LawNote>,
    #[serde(default)]
    institutions: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddOn {
    pub manifest: Manifest,
}

/// An implementation pack with its domain and add-ons merged in: what a vault reads with.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pack {
    pub manifest: Manifest,
    /// The domain it extends (shipped inside it, never on its own).
    pub domain: Manifest,
    pub addons: Vec<AddOn>,
    pub periods: Option<PeriodsDef>,
    /// The sections of a period, in order, "Other" last.
    pub categories: Vec<CategoryDef>,
    pub groups: Vec<GroupDef>,
    /// Concrete types only.
    pub types: Vec<TypeDef>,
    pub expect: Vec<Expectation>,
    pub figures: Vec<FigureDef>,
    pub export: Option<ExportDef>,
    pub reference: Vec<ReferenceDef>,
    pub law: Vec<LawNote>,
    /// Companies whose name heading a page says it is from the pack's country.
    pub institutions: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("pack file {0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("pack file {0}: {1}")]
    Yaml(String, serde_norway::Error),
    #[error("pack bundle: {0}")]
    Json(serde_json::Error),
    #[error("pack {0} needs a newer Pramanam (pack format {1})")]
    TooNew(String, u32),
    #[error("pack {0} extends {1}, which is not installed")]
    MissingParent(String, String),
    #[error("pack {0} is not valid: {1}")]
    Invalid(String, String),
}

// ---------------------------------------------------------------------------------------------
// Reading folders

/// A pack's files by path inside the pack (`pack.yaml`, `types/payslip.yaml`, `law/80c.md`), as
/// text. How a pack travels when it is not a folder.
pub type PackFiles = BTreeMap<String, String>;

/// The files of a pack folder that make up the pack: YAML at the top and in `types/`, Markdown
/// in `law/`.
pub fn read_pack_files(dir: &Path) -> Result<PackFiles, PackError> {
    let mut out = PackFiles::new();
    for (sub, ext) in [("", "yaml"), ("types", "yaml"), ("law", "md")] {
        let d = if sub.is_empty() {
            dir.to_owned()
        } else {
            dir.join(sub)
        };
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(PackError::Io(d, e)),
        };
        for p in entries.flatten().map(|e| e.path()) {
            if p.is_file() && p.extension().is_some_and(|e| e == ext) {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                let key = if sub.is_empty() {
                    name.into_owned()
                } else {
                    format!("{sub}/{name}")
                };
                let text = std::fs::read_to_string(&p).map_err(|e| PackError::Io(p.clone(), e))?;
                out.insert(key, text);
            }
        }
    }
    Ok(out)
}

fn read_yaml<T: serde::de::DeserializeOwned>(
    files: &PackFiles,
    origin: &str,
    name: &str,
) -> Result<Option<T>, PackError> {
    match files.get(name) {
        Some(s) => serde_norway::from_str(s)
            .map(Some)
            .map_err(|e| PackError::Yaml(format!("{origin}/{name}"), e)),
        None => Ok(None),
    }
}

/// Files under `dir/` ending in `.ext`, in name order.
fn files_in<'a>(files: &'a PackFiles, dir: &str, ext: &str) -> Vec<&'a str> {
    let prefix = format!("{dir}/");
    let suffix = format!(".{ext}");
    files
        .keys()
        .filter(|k| k.starts_with(&prefix) && k.ends_with(&suffix))
        .map(String::as_str)
        .collect()
}

/// A law note: YAML front matter between `---` lines, then the Markdown gist.
fn read_law(text: &str, origin: &str) -> Result<LawNote, PackError> {
    let bad = |why: &str| {
        PackError::Invalid(
            origin.to_owned(),
            format!("law note {why} (it starts with YAML between --- lines)"),
        )
    };
    let text = text.replace("\r\n", "\n");
    let rest = text
        .strip_prefix("---\n")
        .ok_or_else(|| bad("has no front matter"))?;
    let (front, body) = rest
        .split_once("\n---\n")
        .ok_or_else(|| bad("front matter is not closed"))?;
    let mut note: LawNote =
        serde_norway::from_str(front).map_err(|e| PackError::Yaml(origin.to_owned(), e))?;
    note.body = body.trim().to_owned();
    Ok(note)
}

fn read_source(dir: &Path) -> Result<Source, PackError> {
    source_from_files(&read_pack_files(dir)?, &dir.display().to_string())
}

/// A pack from its files; `origin` names it in errors.
fn source_from_files(files: &PackFiles, origin: &str) -> Result<Source, PackError> {
    let manifest: Manifest = read_yaml(files, origin, "pack.yaml")?.ok_or_else(|| {
        PackError::Io(
            PathBuf::from(format!("{origin}/pack.yaml")),
            std::io::Error::from(std::io::ErrorKind::NotFound),
        )
    })?;
    let mut types = Vec::new();
    for name in files_in(files, "types", "yaml") {
        types.push(read_yaml::<RawType>(files, origin, name)?.expect("listed file exists"));
    }
    let mut law = Vec::new();
    for name in files_in(files, "law", "md") {
        law.push(read_law(&files[name], &format!("{origin}/{name}"))?);
    }
    Ok(Source {
        pack: manifest,
        periods: read_yaml(files, origin, "periods.yaml")?,
        categories: read_yaml(files, origin, "categories.yaml")?.unwrap_or_default(),
        groups: read_yaml(files, origin, "groups.yaml")?.unwrap_or_default(),
        fields: read_yaml(files, origin, "fields.yaml")?.unwrap_or_default(),
        types,
        expectations: read_yaml(files, origin, "expectations.yaml")?.unwrap_or_default(),
        figures: read_yaml(files, origin, "figures.yaml")?.unwrap_or_default(),
        export: read_yaml(files, origin, "export.yaml")?,
        reference: read_yaml(files, origin, "reference.yaml")?.unwrap_or_default(),
        law,
        institutions: read_yaml(files, origin, "institutions.yaml")?.unwrap_or_default(),
    })
}

/// A folder and the folders it extends, found next to it, parents first.
fn read_with_parents(dir: &Path) -> Result<Vec<Source>, PackError> {
    let mut chain = vec![read_source(dir)?];
    while let Some(parent) = chain[0].pack.extends.clone() {
        let pdir = dir.parent().unwrap_or(Path::new(".")).join(&parent);
        if !pdir.join("pack.yaml").is_file() {
            return Err(PackError::MissingParent(chain[0].pack.id.clone(), parent));
        }
        chain.insert(0, read_source(&pdir)?);
        if chain.len() > 4 {
            return Err(PackError::Invalid(parent, "extends itself".into()));
        }
    }
    Ok(chain)
}

// ---------------------------------------------------------------------------------------------
// Merging the layers

/// Merge a domain, an implementation and its add-ons into one pack, checking every reference.
fn resolve(domain: &Source, imp: &Source, addons: &[&Source]) -> Result<Pack, PackError> {
    let id = imp.pack.id.clone();
    for s in [domain, imp].into_iter().chain(addons.iter().copied()) {
        if s.pack.format > ENGINE_FORMAT {
            return Err(PackError::TooNew(s.pack.id.clone(), s.pack.format));
        }
    }
    let layers: Vec<&Source> = [domain, imp]
        .into_iter()
        .chain(addons.iter().copied())
        .collect();

    // Categories, groups and shared fields: later layers add, or relabel by id.
    let mut categories: Vec<CategoryDef> = Vec::new();
    let mut groups: Vec<GroupDef> = Vec::new();
    let mut fields: BTreeMap<String, FieldDef> = BTreeMap::new();
    for s in &layers {
        for c in &s.categories {
            match categories.iter_mut().find(|x| x.id == c.id) {
                Some(x) => *x = c.clone(),
                None => categories.push(c.clone()),
            }
        }
        for g in &s.groups {
            match groups.iter_mut().find(|x| x.id == g.id) {
                Some(x) => *x = g.clone(),
                None => groups.push(g.clone()),
            }
        }
        for f in &s.fields {
            fields.insert(f.id.clone(), f.clone());
        }
    }
    if !categories.iter().any(|c| c.id == OTHER_CATEGORY) {
        categories.push(CategoryDef {
            id: OTHER_CATEGORY.into(),
            label: "Other".into(),
            about: "Anything that fits no other section.".into(),
        });
    }

    // Types: each layer fills in or extends the one before.
    let mut problems: Vec<String> = Vec::new();
    let mut merged: Vec<(RawType, Vec<FieldDef>, String)> = Vec::new();
    for s in &layers {
        for t in &s.types {
            let mut own = Vec::new();
            for f in &t.fields {
                match f {
                    FieldRef::Def(d) => own.push(d.clone()),
                    FieldRef::Id(i) => match fields.get(i) {
                        Some(d) => own.push(d.clone()),
                        None => problems.push(format!("type {}: unknown field {i}", t.id)),
                    },
                }
            }
            match merged.iter_mut().find(|(x, _, _)| x.id == t.id) {
                Some((x, fs, origin)) => {
                    let was_abstract = x.is_abstract;
                    x.label = t.label.clone().or(x.label.take());
                    x.category = t.category.clone().or(x.category.take());
                    x.group = t.group.clone().or(x.group.take());
                    x.period_from = t.period_from.clone().or(x.period_from.take());
                    x.year_by_name = t.year_by_name.or(x.year_by_name);
                    x.any_country = t.any_country.or(x.any_country);
                    x.view = t.view.clone().or(x.view.take());
                    x.table = t.table.clone().or(x.table.take());
                    x.name = t.name.clone().or(x.name.take());
                    x.notes = match (x.notes.take(), &t.notes) {
                        (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
                        (a, b) => a.or(b.clone()),
                    };
                    if let Some(r) = &t.recognise {
                        let mine = x.recognise.get_or_insert_with(Recognise::default);
                        if r.about.is_some() {
                            mine.about = r.about.clone();
                        }
                        mine.words.extend(r.words.iter().cloned());
                        mine.titles.extend(r.titles.iter().cloned());
                    }
                    x.law.extend(t.law.iter().cloned());
                    x.is_abstract = t.is_abstract && was_abstract;
                    for f in own {
                        if !fs.iter().any(|g| g.id == f.id) {
                            fs.push(f);
                        }
                    }
                    if was_abstract && !x.is_abstract {
                        *origin = s.pack.stamp();
                    }
                }
                None => merged.push((t.clone(), own, s.pack.stamp())),
            }
        }
    }
    let jurisdiction = imp.pack.country.clone().unwrap_or_default();
    let mut types = Vec::new();
    for (t, fs, origin) in merged {
        if t.is_abstract {
            continue; // a shape no layer filled in
        }
        let Some(label) = t.label.clone() else {
            problems.push(format!("type {} has no label", t.id));
            continue;
        };
        let category = t.category.clone().unwrap_or_else(|| OTHER_CATEGORY.into());
        if !categories.iter().any(|c| c.id == category) {
            problems.push(format!("type {}: unknown category {category}", t.id));
        }
        if let Some(g) = &t.group {
            if !groups.iter().any(|x| &x.id == g) {
                problems.push(format!("type {}: unknown group {g}", t.id));
            }
        }
        if let Some(tb) = &t.table {
            if tb != "transactions" {
                problems.push(format!("type {}: unknown table {tb}", t.id));
            }
        }
        let period_from = t.period_from.clone().unwrap_or_else(|| "period.end".into());
        if !["period.end", "period.start", "issued", "none"].contains(&period_from.as_str()) {
            problems.push(format!("type {}: unknown period_from {period_from}", t.id));
        }
        let r = t.recognise.clone().unwrap_or_default();
        let read = t.read.clone().unwrap_or_default();
        for x in read.shared.iter().flatten() {
            if !SHARED_LISTS.contains(&x.as_str()) {
                problems.push(format!("type {}: unknown shared list {x}", t.id));
            }
        }
        for k in &read.values_from {
            if !read.page_kinds.iter().any(|p| &p.id == k) {
                problems.push(format!("type {}: values_from: unknown page kind {k}", t.id));
            }
        }
        let mut ids: Vec<&str> = Vec::new();
        for l in &read.lists {
            if ids.contains(&l.id.as_str()) || SHARED_LISTS.contains(&l.id.as_str()) {
                problems.push(format!("type {}: list {} given twice", t.id, l.id));
            }
            ids.push(&l.id);
            if l.max == 0 || l.max > 500 {
                problems.push(format!(
                    "type {}: list {}: max must be 1 to 500",
                    t.id, l.id
                ));
            }
            if l.columns.is_empty() {
                problems.push(format!("type {}: list {} has no columns", t.id, l.id));
            }
        }
        if let Some(v) = &t.view {
            if !VIEW_KINDS.contains(&v.kind.as_str()) {
                problems.push(format!("type {}: unknown view {}", t.id, v.kind));
            }
            let country = v.country.as_ref().filter(|c| *c != "issuer");
            let used = [&v.headline, &v.whole, &v.rest, &v.from, &v.to];
            let used = used.into_iter().flatten().chain(country);
            for f in used.chain(&v.parts).chain(&v.steps) {
                if !fs.iter().any(|x| &x.id == f) {
                    problems.push(format!("type {}: view: unknown field {f}", t.id));
                }
            }
            if v.kind == "brokerage" && v.rows.as_ref().is_some_and(|r| r.amount.is_none()) {
                problems.push(format!("type {}: view: rows need an amount", t.id));
            }
            for r in [&v.rows, &v.spans].into_iter().flatten() {
                match read.lists.iter().find(|l| l.id == r.list) {
                    None => problems.push(format!("type {}: view: unknown list {}", t.id, r.list)),
                    Some(l) => {
                        for c in r.columns() {
                            if !l.columns.iter().any(|x| &x.id == c) {
                                problems.push(format!("type {}: view: unknown column {c}", t.id));
                            }
                        }
                    }
                }
            }
        }
        types.push(TypeDef {
            id: t.id.clone(),
            label,
            jurisdiction: jurisdiction.clone(),
            category,
            account: t.group.as_deref() == Some("account"),
            group: t.group.clone(),
            about: r.about,
            hints: r.words,
            titles: r.titles,
            period_from,
            year_by_name: t.year_by_name.unwrap_or(false),
            any_country: t.any_country.unwrap_or(false),
            table: t.table.is_some(),
            fields: fs,
            name: t.name.clone(),
            notes: t.notes.clone(),
            read,
            view: t.view.clone(),
            law: t.law.clone(),
            origin,
        });
    }

    let stamp = |s: &Source| s.pack.stamp();
    let mut expect = Vec::new();
    let mut figures = Vec::new();
    let mut reference = Vec::new();
    let mut law = Vec::new();
    let mut institutions: Vec<String> = Vec::new();
    for s in &layers {
        institutions.extend(s.institutions.iter().cloned());
        expect.extend(s.expectations.iter().cloned().map(|mut e| {
            e.origin = stamp(s);
            e
        }));
        figures.extend(s.figures.iter().cloned().map(|mut f| {
            f.origin = stamp(s);
            f
        }));
        reference.extend(s.reference.iter().cloned().map(|mut r| {
            r.origin = stamp(s);
            r
        }));
        law.extend(s.law.iter().cloned().map(|mut n| {
            n.origin = stamp(s);
            n
        }));
    }
    let periods = layers.iter().rev().find_map(|s| s.periods.clone());
    let export = layers.iter().rev().find_map(|s| s.export.clone());

    // Every reference must resolve.
    let has_type = |t: &str| types.iter().any(|x| x.id == t);
    let has_law = |l: &str| law.iter().any(|n| n.id == l);
    for e in &expect {
        if !EXPECTATION_OPERATORS.contains(&e.operator.as_str()) {
            problems.push(format!(
                "expectation {}: unknown operator {}",
                e.id, e.operator
            ));
        }
        if !has_type(&e.doc_type) {
            problems.push(format!("expectation {}: unknown type {}", e.id, e.doc_type));
        }
        if let Some(w) = &e.when {
            if !has_type(w) {
                problems.push(format!("expectation {}: unknown type {w}", e.id));
            }
        }
        if !["period", "issuer"].contains(&e.per.as_str()) && !groups.iter().any(|g| g.id == e.per)
        {
            problems.push(format!("expectation {}: unknown per {}", e.id, e.per));
        }
        if e.operator == "each-interval" && e.every.as_deref() != Some("month") {
            problems.push(format!("expectation {}: every must be month", e.id));
        }
    }
    for f in &figures {
        if !FIGURE_OPERATORS.contains(&f.operator.as_str()) {
            problems.push(format!("figure {}: unknown operator {}", f.id, f.operator));
        }
        for t in &f.types {
            if !has_type(t) {
                problems.push(format!("figure {}: unknown type {t}", f.id));
            }
        }
        if f.operator == "sum-field" && f.field.is_none() {
            problems.push(format!("figure {}: sum-field needs a field", f.id));
        }
    }
    let mut cited: Vec<(String, &String)> = Vec::new();
    for t in &types {
        cited.extend(t.law.iter().map(|l| (format!("type {}", t.id), l)));
    }
    for e in &expect {
        cited.extend(e.law.iter().map(|l| (format!("expectation {}", e.id), l)));
    }
    for f in &figures {
        cited.extend(f.law.iter().map(|l| (format!("figure {}", f.id), l)));
    }
    for r in &reference {
        cited.extend(r.law.iter().map(|l| (format!("reference {}", r.id), l)));
    }
    if let Some(p) = &periods {
        cited.extend(p.law.iter().map(|l| ("periods".to_owned(), l)));
    }
    for (who, l) in cited {
        if !has_law(l) {
            problems.push(format!("{who}: unknown law note {l}"));
        }
    }
    for n in &law {
        if !n.url.starts_with("https://") {
            problems.push(format!("law note {}: url must be https", n.id));
        }
    }
    if let Some(p) = &periods {
        if let Err(e) = check_periods(p) {
            problems.push(e);
        }
    }
    for n in &institutions {
        if n.trim().len() < 4 {
            problems.push(format!(
                "institutions: \u{201c}{n}\u{201d} is too short to be sure of"
            ));
        }
    }
    if !problems.is_empty() {
        return Err(PackError::Invalid(id, problems.join("; ")));
    }

    Ok(Pack {
        manifest: imp.pack.clone(),
        domain: domain.pack.clone(),
        addons: addons
            .iter()
            .map(|a| AddOn {
                manifest: a.pack.clone(),
            })
            .collect(),
        periods,
        categories,
        groups,
        types,
        expect,
        figures,
        export,
        reference,
        law,
        institutions,
    })
}

/// The engine's years are the Indian financial year and calendar years.
fn check_periods(p: &PeriodsDef) -> Result<(), String> {
    if p.kind != "yearly" {
        return Err(format!("periods: unknown kind {}", p.kind));
    }
    match (p.jurisdiction.as_str(), p.starts.as_str()) {
        ("IN", "04-01") | ("US" | "CA", "01-01") => Ok(()),
        (j, s) => Err(format!(
            "periods: years starting {s} in {j} are not supported"
        )),
    }
}

impl Pack {
    /// The country the pack is for.
    pub fn country(&self) -> Option<Jurisdiction> {
        Jurisdiction::from_id(self.manifest.country.as_deref()?)
    }

    /// Load an implementation folder with the domain it extends (found next to it), under a
    /// development license. Add-ons are merged by [`Packs::load`].
    pub fn from_dir(dir: &Path) -> Result<Pack, PackError> {
        let chain = read_with_parents(dir)?;
        match chain.as_slice() {
            [domain, imp] if imp.pack.kind == PackKind::Implementation => resolve(domain, imp, &[]),
            _ => Err(PackError::Invalid(
                dir.display().to_string(),
                "not an implementation pack that extends a domain".into(),
            )),
        }
    }

    /// The type definition for `t`, if this pack knows it.
    pub fn type_def(&self, t: &str) -> Option<&TypeDef> {
        self.types.iter().find(|d| d.id == t)
    }

    /// The category a type files into.
    pub fn category(&self, id: &str) -> Option<&CategoryDef> {
        self.categories.iter().find(|c| c.id == id)
    }

    /// The label of a year from the pack's period names.
    pub fn period_label(&self, y: &TaxYear, long: bool) -> Option<String> {
        let p = self.periods.as_ref()?;
        if Jurisdiction::from_id(&p.jurisdiction) != Some(y.jurisdiction()) {
            return None;
        }
        let (start, end) = y.bounds();
        let name = p
            .names
            .iter()
            .find(|n| n.from.is_none_or(|f| start >= f) && n.until.is_none_or(|u| start <= u))?;
        let template = if long {
            name.long.as_deref().unwrap_or(&name.label)
        } else {
            &name.label
        };
        Some(period_text(template, start.year(), end.year()))
    }
}

/// Fill `{start}`, `{end}`, `{next}` (and their `:yy` forms) in a period name.
fn period_text(template: &str, start: i32, end: i32) -> String {
    let yy = |y: i32| format!("{:02}", y.rem_euclid(100));
    template
        .replace("{start:yy}", &yy(start))
        .replace("{end:yy}", &yy(end))
        .replace("{next:yy}", &yy(end + 1))
        .replace("{start}", &start.to_string())
        .replace("{end}", &end.to_string())
        .replace("{next}", &(end + 1).to_string())
}

/// Where packs are looked for, later folders winning: this repository's `packs/`, a `packs`
/// folder beside the program, and the folder `PRAMANAM_PACKS` names.
pub fn default_locations() -> Vec<PathBuf> {
    let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs")];
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_owned))
    {
        dirs.push(exe_dir.join("packs"));
    }
    if let Some(p) = std::env::var_os("PRAMANAM_PACKS") {
        dirs.push(PathBuf::from(p));
    }
    dirs
}

/// Every pack found in the default locations, with what kept any from loading.
pub fn load_installed() -> (Packs, Vec<String>) {
    load_installed_selected(&|_| true)
}

/// The packs `keep` accepts, from the default locations.
pub fn load_installed_selected(keep: &dyn Fn(&str) -> bool) -> (Packs, Vec<String>) {
    Packs::load_selected(&default_locations(), keep)
}

/// Implementations and add-ons in the default locations, whether chosen or not.
pub fn available_installed() -> Vec<Manifest> {
    Packs::available(&default_locations())
}

fn sources_from_bundles(bundles: &[PackFiles]) -> (BTreeMap<String, Source>, Vec<String>) {
    let mut sources = BTreeMap::new();
    let mut problems = Vec::new();
    for (i, files) in bundles.iter().enumerate() {
        match source_from_files(files, &format!("bundled pack {}", i + 1)) {
            Ok(s) => {
                sources.insert(s.pack.id.clone(), s);
            }
            Err(e) => problems.push(e.to_string()),
        }
    }
    (sources, problems)
}

/// Every pack source found in `dirs`.
fn read_sources(dirs: &[PathBuf]) -> (BTreeMap<String, Source>, Vec<String>) {
    let mut sources: BTreeMap<String, Source> = BTreeMap::new();
    let mut problems = Vec::new();
    for root in dirs {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("pack.yaml").is_file())
            .collect();
        dirs.sort();
        for d in dirs {
            match read_source(&d) {
                Ok(s) => {
                    sources.insert(s.pack.id.clone(), s);
                }
                Err(e) => problems.push(e.to_string()),
            }
        }
    }
    (sources, problems)
}

// ---------------------------------------------------------------------------------------------
// The packs a vault reads with

#[derive(Clone, Debug, Default, Serialize)]
pub struct Packs {
    pub packs: Vec<Pack>,
}

impl Packs {
    /// Load the packs found in `dirs` (each a folder of packs) and merge each implementation with
    /// its domain and add-ons. Problems are returned alongside, so one bad pack does not stop
    /// the rest.
    pub fn load(dirs: &[PathBuf]) -> (Packs, Vec<String>) {
        Self::load_selected(dirs, &|_| true)
    }

    /// Like [`Packs::load`], keeping only the implementations and add-ons `keep` accepts (by
    /// pack id). Domain packs are kept as parents of what is kept.
    pub fn load_selected(dirs: &[PathBuf], keep: &dyn Fn(&str) -> bool) -> (Packs, Vec<String>) {
        let (mut sources, mut problems) = read_sources(dirs);
        sources.retain(|id, s| s.pack.kind == PackKind::Domain || keep(id));
        Self::merge(&sources, &mut problems)
    }

    /// The implementations and add-ons found, unmerged: what the user can choose from.
    pub fn available(dirs: &[PathBuf]) -> Vec<Manifest> {
        read_sources(dirs)
            .0
            .into_values()
            .map(|s| s.pack)
            .filter(|m| m.kind != PackKind::Domain)
            .collect()
    }

    /// Packs from in-memory files (each one pack), keeping only what `keep` accepts (by pack id;
    /// domain packs are kept as parents).
    pub fn from_files(bundles: &[PackFiles], keep: &dyn Fn(&str) -> bool) -> (Packs, Vec<String>) {
        let (mut sources, mut problems) = sources_from_bundles(bundles);
        sources.retain(|id, s| s.pack.kind == PackKind::Domain || keep(id));
        Self::merge(&sources, &mut problems)
    }

    /// The implementations and add-ons among `bundles`, unmerged.
    pub fn available_in(bundles: &[PackFiles]) -> Vec<Manifest> {
        sources_from_bundles(bundles)
            .0
            .into_values()
            .map(|s| s.pack)
            .filter(|m| m.kind != PackKind::Domain)
            .collect()
    }

    fn merge(
        sources: &BTreeMap<String, Source>,
        problems: &mut Vec<String>,
    ) -> (Packs, Vec<String>) {
        let mut out = Packs::default();
        for imp in sources.values() {
            if imp.pack.kind != PackKind::Implementation {
                continue;
            }
            let Some(domain) = imp.pack.extends.as_ref().and_then(|d| sources.get(d)) else {
                problems.push(
                    PackError::MissingParent(
                        imp.pack.id.clone(),
                        imp.pack.extends.clone().unwrap_or_default(),
                    )
                    .to_string(),
                );
                continue;
            };
            let addons: Vec<&Source> = sources
                .values()
                .filter(|s| {
                    s.pack.kind == PackKind::AddOn
                        && s.pack.extends.as_deref() == Some(&imp.pack.id)
                })
                .collect();
            match resolve(domain, imp, &addons) {
                Ok(p) => out.add(p),
                Err(e) => problems.push(e.to_string()),
            }
        }
        for s in sources.values() {
            if s.pack.kind == PackKind::AddOn
                && !s
                    .pack
                    .extends
                    .as_ref()
                    .is_some_and(|b| out.packs.iter().any(|p| &p.manifest.id == b))
            {
                problems.push(
                    PackError::MissingParent(
                        s.pack.id.clone(),
                        s.pack.extends.clone().unwrap_or_default(),
                    )
                    .to_string(),
                );
            }
        }
        (out, std::mem::take(problems))
    }

    /// Add a pack; a later copy of the same pack id replaces the earlier one. Its document types
    /// become known to the engine.
    pub fn add(&mut self, p: Pack) {
        self.packs.retain(|x| x.manifest.id != p.manifest.id);
        self.packs.push(p);
        let p = &self.packs[self.packs.len() - 1];
        for t in &p.types {
            let country = Jurisdiction::from_id(&t.jurisdiction).filter(|_| !t.any_country);
            DocumentType::register(&t.id, &t.label, country);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }

    /// The pack that knows a type, as "id version", for provenance.
    pub fn reader_of(&self, t: impl Into<Kind>) -> Option<String> {
        self.type_def(t).map(|d| d.origin.clone())
    }

    /// The loaded packs.
    pub fn all(&self) -> &[Pack] {
        &self.packs
    }

    /// The type as its country's pack defines it; without that pack (or a country), as the
    /// first pack that knows the type does.
    pub fn type_def(&self, k: impl Into<Kind>) -> Option<&TypeDef> {
        let k = k.into();
        self.pack_of(k)?.type_def(k.doc_type.as_str())
    }

    /// The pack that reads documents of this kind (see [`Packs::type_def`]).
    pub fn pack_of(&self, k: impl Into<Kind>) -> Option<&Pack> {
        let k = k.into();
        let knows = |p: &&Pack| p.type_def(k.doc_type.as_str()).is_some();
        self.packs
            .iter()
            .filter(|p| k.country.is_some() && p.country() == k.country)
            .find(knows)
            .or_else(|| self.packs.iter().find(knows))
    }

    /// The types a document of country `j` can be: its own pack's, or every pack's when the
    /// country is not known or has no pack.
    pub fn types_for(&self, j: Option<Jurisdiction>) -> Vec<DocumentType> {
        match self.packs.iter().find(|p| j.is_some() && p.country() == j) {
            Some(p) => p
                .types
                .iter()
                .map(|d| DocumentType::from_id(&d.id))
                .collect(),
            None => self.known_types(),
        }
    }

    /// Document types the packs know, in pack order, each once.
    pub fn known_types(&self) -> Vec<DocumentType> {
        let mut out = Vec::new();
        for d in self.packs.iter().flat_map(|p| &p.types) {
            let t = DocumentType::from_id(&d.id);
            if t != DocumentType::Other && !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }

    pub fn knows(&self, t: DocumentType) -> bool {
        self.type_def(t).is_some()
    }

    /// The type's schema from its pack; with no pack for it, generic (no fields, no table).
    pub fn schema(&self, k: impl Into<Kind>) -> DocSchema {
        let k = k.into();
        let t = k.doc_type;
        match self.type_def(k) {
            Some(d) => DocSchema {
                doc_type: t,
                fields: d
                    .fields
                    .iter()
                    .map(|f| FieldSpec {
                        id: f.id.clone(),
                        label: f.label.clone(),
                        kind: f.kind,
                    })
                    .collect(),
                table: d.table.then(schema::transaction_columns),
            },
            None => schema::generic(t),
        }
    }

    /// The label of a field id on documents of kind `t`; else in any pack; else the id spelled
    /// out. The same value can sit in another box on another form.
    pub fn label_of(&self, t: impl Into<Kind>, field: &str) -> String {
        self.type_def(t)
            .into_iter()
            .chain(self.packs.iter().flat_map(|p| &p.types))
            .flat_map(|t| &t.fields)
            .find(|f| f.id == field)
            .map(|f| f.label.clone())
            .unwrap_or_else(|| schema::label_of(field))
    }

    fn periods_for(&self, j: Jurisdiction) -> Option<&Pack> {
        self.packs.iter().find(|p| {
            p.periods
                .as_ref()
                .is_some_and(|d| Jurisdiction::from_id(&d.jurisdiction) == Some(j))
        })
    }

    /// The tax year a date falls in, if a pack gives years for the jurisdiction.
    pub fn tax_year(&self, j: Jurisdiction, date: NaiveDate) -> Option<TaxYear> {
        self.periods_for(j).map(|_| TaxYear::containing(j, date))
    }

    /// The first year named in `text` by the words of `j`'s pack ("Financial Year 2024-25" →
    /// FY 2024-25), with the words as printed. Code reads the year; nothing is guessed: the
    /// two years must follow each other.
    pub fn year_named(&self, j: Jurisdiction, text: &str) -> Option<(TaxYear, String)> {
        self.years_named(j, text).into_iter().next()
    }

    /// The year a bare range such as `2026-27` names, or a bare `2024` where years are calendar
    /// years, read as the pack's own year (no offset).
    pub fn year_of_range(&self, j: Jurisdiction, text: &str) -> Option<TaxYear> {
        static ONE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^\s*((?:19|20)\d\d)\s*$").expect("valid pattern")
        });
        if let Some(c) = ONE.captures(text) {
            let periods = self.periods_for(j)?.periods.as_ref()?;
            let start = NaiveDate::from_ymd_opt(c[1].parse().ok()?, 1, 1)?;
            return (periods.starts == "01-01").then(|| TaxYear::containing(j, start));
        }
        static BARE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^\s*((?:19|20)\d\d)\s*[-–/]\s*(\d{2}|\d{4})\s*$")
                .expect("valid pattern")
        });
        let c = BARE.captures(text)?;
        let first: i32 = c[1].parse().ok()?;
        let second: i32 = c[2].parse().ok()?;
        let follows = if c[2].len() == 2 {
            second == (first + 1) % 100
        } else {
            second == first + 1
        };
        let periods = self.periods_for(j)?.periods.as_ref()?;
        let (m, d) = periods.starts.split_once('-')?;
        let start = NaiveDate::from_ymd_opt(first, m.parse().ok()?, d.parse().ok()?)?;
        follows.then(|| TaxYear::containing(j, start))
    }

    /// Every year named in `text`, in the order they appear, with the words as printed.
    pub fn years_named(&self, j: Jurisdiction, text: &str) -> Vec<(TaxYear, String)> {
        self.years_named_at(j, text)
            .into_iter()
            .map(|(_, y, p)| (y, p))
            .collect()
    }

    fn years_named_at(&self, j: Jurisdiction, text: &str) -> Vec<(usize, TaxYear, String)> {
        static RANGE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            // Up to a few marks between the words and the years: "Year: ", "Year (AY) | ".
            regex::Regex::new(
                r"^[^0-9a-z]{0,6}(?:\([a-z.]{1,4}\))?[^0-9a-z]{0,6}((?:19|20)\d\d)\s*[-–/]\s*(\d{2}|\d{4})\b",
            )
                .expect("valid pattern")
        });
        let Some(periods) = self.periods_for(j).and_then(|p| p.periods.as_ref()) else {
            return Vec::new();
        };
        let Some((m, d)) = periods
            .starts
            .split_once('-')
            .and_then(|(m, d)| Some((m.parse::<u32>().ok()?, d.parse::<u32>().ok()?)))
        else {
            return Vec::new();
        };
        let calendar = (m, d) == (1, 1);
        let lower = text.to_lowercase();
        let mut found: Vec<(usize, TaxYear, String)> = Vec::new();
        for p in &periods.printed {
            for w in &p.words {
                let mut from = 0;
                while let Some(i) = lower[from..].find(w.as_str()).map(|i| i + from) {
                    from = i + w.len();
                    // Whole words only: "ay" is not the end of "pay".
                    let before = lower[..i].chars().next_back();
                    if before.is_some_and(char::is_alphanumeric) {
                        continue;
                    }
                    if calendar {
                        let Some((year, at, end)) = single_year(&lower, i, from) else {
                            continue;
                        };
                        let Some(start) = NaiveDate::from_ymd_opt(year + p.offset, m, d) else {
                            continue;
                        };
                        let printed = text.get(at..end).unwrap_or(&lower[at..end]).trim();
                        found.push((i, TaxYear::containing(j, start), printed.to_owned()));
                        continue;
                    }
                    let Some(c) = RANGE.captures(&lower[from..]) else {
                        continue;
                    };
                    let (Ok(first), Ok(second)) = (c[1].parse::<i32>(), c[2].parse::<i32>()) else {
                        continue;
                    };
                    let follows = if c[2].len() == 2 {
                        second == (first + 1) % 100
                    } else {
                        second == first + 1
                    };
                    if !follows {
                        continue;
                    }
                    let Some(start) = NaiveDate::from_ymd_opt(first + p.offset, m, d) else {
                        continue;
                    };
                    let end = from + c.get(0).map_or(0, |g| g.end());
                    let printed = text.get(i..end).unwrap_or(&lower[i..end]).trim().to_owned();
                    // "Assessment Year" also contains "year": keep the longest words at a place.
                    if !found.iter().any(|(at, _, _)| *at <= i && i < *at + 4) {
                        found.push((i, TaxYear::containing(j, start), printed));
                    }
                }
            }
        }
        found.sort_by_key(|(at, _, _)| *at);
        found
    }

    /// A year's name from its pack ("FY 2024-25", "Tax year 2026-27").
    pub fn year_label(&self, y: &TaxYear) -> String {
        self.periods_for(y.jurisdiction())
            .and_then(|p| p.period_label(y, false))
            .unwrap_or_else(|| y.to_string())
    }

    /// A year's long name ("FY 2024-25 (AY 2025-26)").
    pub fn year_long_label(&self, y: &TaxYear) -> String {
        self.periods_for(y.jurisdiction())
            .and_then(|p| p.period_label(y, true))
            .unwrap_or_else(|| y.to_string())
    }

    /// Each expectation with the id of the pack it is part of.
    pub fn expectations(&self) -> impl Iterator<Item = (&str, &Expectation)> {
        self.packs
            .iter()
            .flat_map(|p| p.expect.iter().map(move |e| (p.manifest.id.as_str(), e)))
    }

    /// Each figure with the id of the pack it is part of.
    pub fn figures(&self) -> impl Iterator<Item = (&str, &FigureDef)> {
        self.packs
            .iter()
            .flat_map(|p| p.figures.iter().map(move |f| (p.manifest.id.as_str(), f)))
    }

    /// The pack whose type puts documents of type `t` into accounts, if any.
    pub fn account_pack(&self, k: impl Into<Kind>) -> Option<&str> {
        let k = k.into();
        self.type_def(k).filter(|d| d.account)?;
        self.pack_of(k).map(|p| p.manifest.id.as_str())
    }

    /// The pack whose periods give tax years in `j`, if any.
    pub fn calendar_pack(&self, j: Jurisdiction) -> Option<&str> {
        self.periods_for(j).map(|p| p.manifest.id.as_str())
    }

    /// Law notes whose words appear in `question`, most matching first.
    pub fn law_for(&self, question: &str, limit: usize) -> Vec<&LawNote> {
        let q = format!(" {} ", question.to_lowercase());
        let mut scored: Vec<(usize, &LawNote)> = self
            .packs
            .iter()
            .flat_map(|p| &p.law)
            .map(|n| {
                let hits = n
                    .words
                    .iter()
                    .filter(|w| {
                        let w = w.to_lowercase();
                        // Short words (80c, ais) must stand alone; longer ones may be inside.
                        if w.len() <= 4 {
                            q.split(|c: char| !c.is_alphanumeric()).any(|t| t == w)
                        } else {
                            q.contains(&w)
                        }
                    })
                    .count();
                (hits, n)
            })
            .filter(|(h, _)| *h > 0)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.id.cmp(&b.1.id)));
        scored.into_iter().take(limit).map(|(_, n)| n).collect()
    }
}

/// A single year right after the words at `from..to` of `text`, or right before them: the year,
/// and where the words and it start and end. Not a year that is part of a date, a range, or a
/// form's revision ("Rev. January 2024").
fn single_year(text: &str, from: usize, to: usize) -> Option<(i32, usize, usize)> {
    static AFTER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[^0-9a-z]{0,6}((?:19|20)\d\d)(\s*[-–/]\s*\d|[0-9a-z])?")
            .expect("valid pattern")
    });
    static BEFORE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b((?:19|20)\d\d)[^0-9a-z]{0,3}$").expect("valid pattern")
    });
    if let Some(c) = AFTER.captures(&text[to..]) {
        if c.get(2).is_none() {
            return Some((c[1].parse().ok()?, from, to + c.get(1)?.end()));
        }
    }
    let y = BEFORE.captures(&text[..from])?.get(1)?;
    // What stands before the year: a day ("January 15, 2024"), a month or "Rev." make it a date.
    let left = &text[..y.start()];
    let dated = left.ends_with(['/', '-', '.', '–'])
        || left.trim_end().ends_with(',')
        || left
            .split(|c: char| !c.is_alphanumeric())
            .rfind(|w| !w.is_empty())
            .is_some_and(|w| {
                w == "rev"
                    || [
                        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct",
                        "nov", "dec",
                    ]
                    .iter()
                    .any(|m| w.starts_with(m))
            });
    (!dated).then_some((y.as_str().parse().ok()?, y.start(), to))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs")
    }

    pub(crate) fn india_dir() -> PathBuf {
        root().join("finance-india")
    }

    fn usa_dir() -> PathBuf {
        root().join("finance-usa")
    }

    fn canada_dir() -> PathBuf {
        root().join("finance-canada")
    }

    #[test]
    fn the_india_pack_merges_its_domain() {
        let mut packs = Packs::default();
        let p = Pack::from_dir(&india_dir()).unwrap();
        assert_eq!(p.domain.id, "finance");
        assert_eq!(p.categories.last().unwrap().id, OTHER_CATEGORY);
        packs.add(p);
        let s = packs.schema(DocumentType::BankStatement);
        assert!(s.table.is_some());
        assert!(
            s.fields.iter().any(|f| f.id == "closing_balance"),
            "from the domain's abstract type"
        );
        let payslip = DocumentType::from_id("payslip");
        assert_ne!(payslip, DocumentType::Other, "pack types are known");
        assert_eq!(payslip.label(), "Payslip");
        let ps = packs.type_def(payslip).unwrap();
        assert_eq!(ps.category, "income");
        assert_eq!(ps.group.as_deref(), Some("employer"));
        assert!(ps.fields.iter().any(|f| f.id == "gross_pay"));
        assert!(ps.fields.iter().any(|f| f.id == "hra"));
        assert_eq!(ps.origin, "finance-india 2027.1.1");
        assert!(packs.type_def(DocumentType::BankStatement).unwrap().account);
        assert!(!packs.knows(DocumentType::W2), "India only");
        let d = NaiveDate::from_ymd_opt(2025, 5, 1).unwrap();
        let y = packs.tax_year(Jurisdiction::India, d).unwrap();
        assert_eq!(packs.year_label(&y), "FY 2025-26");
        assert_eq!(packs.year_long_label(&y), "FY 2025-26 (AY 2026-27)");
        let later = packs
            .tax_year(
                Jurisdiction::India,
                NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
            )
            .unwrap();
        assert_eq!(packs.year_label(&later), "Tax year 2026-27");
        assert!(packs.tax_year(Jurisdiction::UnitedStates, d).is_none());
        assert!(Packs::default().tax_year(Jurisdiction::India, d).is_none());
    }

    #[test]
    fn the_usa_pack_reads_individual_returns() {
        let mut packs = Packs::default();
        packs.add(Pack::from_dir(&usa_dir()).unwrap());
        assert_eq!(packs.type_def(DocumentType::W2).unwrap().label, "Form W-2");
        assert_eq!(
            packs.type_def(DocumentType::Form1099Int).unwrap().label,
            "Form 1099-INT"
        );
        assert_eq!(
            packs
                .type_def(DocumentType::from_id("retirement-statement"))
                .unwrap()
                .category,
            "retirement"
        );
        assert!(
            packs
                .type_def(DocumentType::BrokerageStatement)
                .unwrap()
                .account
        );
        assert_eq!(
            packs
                .type_def(DocumentType::from_id("precious-metals-statement"))
                .unwrap()
                .label,
            "Precious metals statement"
        );
        assert_eq!(
            packs
                .type_def(DocumentType::from_id("form-5498"))
                .unwrap()
                .category,
            "retirement"
        );
        let d = NaiveDate::from_ymd_opt(2025, 5, 1).unwrap();
        let y = packs.tax_year(Jurisdiction::UnitedStates, d).unwrap();
        assert_eq!(packs.year_label(&y), "TY 2025");
        assert_eq!(packs.year_long_label(&y), "Tax year 2025");
    }

    #[test]
    fn the_canada_pack_reads_individual_returns() {
        let mut packs = Packs::default();
        packs.add(Pack::from_dir(&canada_dir()).unwrap());
        assert_eq!(packs.type_def(DocumentType::T4).unwrap().label, "T4 slip");
        assert_eq!(packs.type_def(DocumentType::T5).unwrap().label, "T5 slip");
        assert_eq!(
            packs
                .type_def(DocumentType::from_id("rrsp-receipt"))
                .unwrap()
                .category,
            "retirement"
        );
        assert!(
            packs
                .type_def(DocumentType::from_id("t5008"))
                .unwrap()
                .fields
                .iter()
                .any(|f| f.id == "proceeds")
        );
        let d = NaiveDate::from_ymd_opt(2025, 5, 1).unwrap();
        let y = packs.tax_year(Jurisdiction::Canada, d).unwrap();
        assert_eq!(packs.year_label(&y), "TY 2025");
        assert_eq!(packs.year_long_label(&y), "Tax year 2025");
    }

    #[test]
    fn a_calendar_year_is_named_by_one_year() {
        let mut p = Packs::default();
        p.add(Pack::from_dir(&usa_dir()).unwrap());
        let us = |s: &str| -> Vec<String> {
            p.years_named(Jurisdiction::UnitedStates, s)
                .iter()
                .map(|(y, printed)| format!("{} = {printed}", p.year_label(y)))
                .collect()
        };
        assert_eq!(
            us("Form W-2 Wage and Tax Statement | 2024 | Copy B"),
            ["TY 2024 = Wage and Tax Statement | 2024"]
        );
        assert_eq!(
            us("Summary of 2022 Proceeds From Broker and Barter Exchange Transactions"),
            ["TY 2022 = 2022 Proceeds From Broker"]
        );
        assert_eq!(
            us("OMB No. 1545-0112 | 2023 | Form 1099-INT"),
            ["TY 2023 = 2023 | Form 1099"]
        );
        assert_eq!(
            us("For calendar year 2024"),
            ["TY 2024 = calendar year 2024"]
        );
        for none in [
            "Form 1099-INT (Rev. January 2024)",
            "(Rev. January 2024) Form 1099-INT",
            "January 15, 2024 Form 1099-INT",
            "01/15/2024 Form 1099-INT",
            "Tax year 2024-25",
            "Tax year 20245",
            "Statement date 2024",
        ] {
            assert!(us(none).is_empty(), "{none}: {:?}", us(none));
        }
        let j = Jurisdiction::UnitedStates;
        assert_eq!(
            p.year_label(&p.year_of_range(j, "2024").unwrap()),
            "TY 2024"
        );

        // Indian years still need both of their years.
        let mut india = Packs::default();
        india.add(Pack::from_dir(&india_dir()).unwrap());
        let j = Jurisdiction::India;
        assert!(india.years_named(j, "Financial year 2024").is_empty());
        assert!(india.year_of_range(j, "2024").is_none());
        assert_eq!(india.years_named(j, "Financial year 2024-25").len(), 1);
    }

    #[test]
    fn a_view_names_rows_by_the_table_they_are_kept_in() {
        let (p, problems) = Packs::load(&[root()]);
        assert!(problems.is_empty(), "{problems:?}");
        let v = p
            .type_def(DocumentType::Form1099B)
            .unwrap()
            .drawn()
            .unwrap();
        assert_eq!(v.kind, "brokerage");
        let rows = v.rows.unwrap();
        assert_eq!(rows.list, "Security sales");
        assert_eq!(rows.amount.as_deref(), Some("Proceeds (box 1d)"));
        // Every country's payslip and statement is drawn the same way.
        for j in [
            Jurisdiction::India,
            Jurisdiction::UnitedStates,
            Jurisdiction::Canada,
        ] {
            for (t, kind) in [("payslip", "payslip"), ("bank-statement", "statement")] {
                let d = p.type_def((DocumentType::from_id(t), Some(j))).unwrap();
                assert_eq!(d.view.as_ref().unwrap().kind, kind);
            }
        }
    }

    #[test]
    fn a_type_two_countries_share_is_read_as_its_own_country_does() {
        let (p, problems) = Packs::load(&[root()]);
        assert!(problems.is_empty(), "{problems:?}");
        // The same id in two packs is the same thing: said to be so, and called the same.
        for a in p.all().iter().flat_map(|x| &x.types) {
            for b in p.all().iter().filter_map(|x| x.type_def(&a.id)) {
                if a.jurisdiction != b.jurisdiction {
                    assert!(a.any_country && b.any_country, "{}: any_country", a.id);
                    assert_eq!(a.label, b.label);
                }
            }
        }
        let t = DocumentType::BankStatement;
        assert_eq!(p.known_types().iter().filter(|x| **x == t).count(), 1);
        for (j, pack) in [
            (Jurisdiction::India, "finance-india"),
            (Jurisdiction::UnitedStates, "finance-usa"),
            (Jurisdiction::Canada, "finance-canada"),
        ] {
            let k = (t, Some(j));
            assert!(p.reader_of(k).unwrap().starts_with(pack));
            assert_eq!(p.type_def(k).unwrap().jurisdiction, j.as_str());
            assert_eq!(p.account_pack(k), Some(pack));
        }
        // A country's own form stays with its pack whatever else is said.
        let w2 = (DocumentType::W2, Some(Jurisdiction::India));
        assert!(p.reader_of(w2).unwrap().starts_with("finance-usa"));
        for (t, label) in [
            (DocumentType::W2, "Federal income tax withheld (box 2)"),
            (
                DocumentType::Form1099Int,
                "Federal income tax withheld (box 4)",
            ),
        ] {
            assert_eq!(p.label_of(t, "federal_tax_withheld"), label);
        }
    }

    #[test]
    fn packs_from_files_match_packs_from_folders() {
        let bundles: Vec<PackFiles> = std::fs::read_dir(root())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("pack.yaml").is_file())
            .map(|p| read_pack_files(&p).unwrap())
            .collect();
        assert!(
            bundles
                .iter()
                .any(|b| b.contains_key("law/80tta.md") || b.keys().any(|k| k.starts_with("law/")))
        );
        let (from_files, problems) = Packs::from_files(&bundles, &|_| true);
        assert!(problems.is_empty(), "{problems:?}");
        let (from_dirs, _) = Packs::load(&[root()]);
        let ids = |p: &Packs| {
            p.packs
                .iter()
                .map(|x| x.manifest.stamp())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&from_files), ids(&from_dirs));
        assert_eq!(
            from_files.packs[0].types.len(),
            from_dirs.packs[0].types.len()
        );
        assert_eq!(from_files.packs[0].law.len(), from_dirs.packs[0].law.len());
        let names: Vec<String> = Packs::available_in(&bundles)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(names.contains(&"finance-india".to_owned()));
    }

    #[test]
    fn only_chosen_packs_load() {
        let all = Packs::available(&[root()]);
        let ids: Vec<&str> = all.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"finance-india") && ids.contains(&"finance-usa"));
        assert!(!ids.contains(&"finance"), "the domain pack is not a choice");

        let (none, problems) = Packs::load_selected(&[root()], &|_| false);
        assert!(none.packs.is_empty() && problems.is_empty(), "{problems:?}");

        let (base, problems) = Packs::load_selected(&[root()], &|id| id == "finance-india");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(base.packs.len(), 1);
    }

    #[test]
    fn law_notes_have_their_gist_and_source() {
        let p = Pack::from_dir(&india_dir()).unwrap();
        let n = p.law.iter().find(|n| n.id == "deduction-80tta").unwrap();
        assert!(n.url.starts_with("https://"));
        assert!(n.body.contains("₹10,000"));
        assert!(!n.body.contains("---"));
        let mut packs = Packs::default();
        packs.add(p);
        let hits = packs.law_for("Can I claim 80TTA on savings interest?", 2);
        assert_eq!(hits[0].id, "deduction-80tta");
        assert!(packs.law_for("what is in my documents", 2).is_empty());
    }

    #[test]
    fn a_broken_reference_refuses_the_pack() {
        let dir = tempfile::tempdir().unwrap();
        for d in ["finance", "finance-india"] {
            copy_dir(&root().join(d), &dir.path().join(d));
        }
        std::fs::write(
            dir.path().join("finance-india/types/oops.yaml"),
            "id: oops\nlabel: Oops\ncategory: nowhere\nlaw: [no-such-note]\n",
        )
        .unwrap();
        let e = Pack::from_dir(&dir.path().join("finance-india"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown category nowhere"), "{e}");
        assert!(e.contains("unknown law note no-such-note"), "{e}");
    }

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                copy_dir(&p, &to.join(e.file_name()));
            } else {
                std::fs::copy(&p, to.join(e.file_name())).unwrap();
            }
        }
    }
}
