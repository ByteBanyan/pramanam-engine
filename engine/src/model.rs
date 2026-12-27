//! Normalized data model. Grows type by type; each new document type needs fingerprint rules, a
//! schema, a synthetic sample and a test.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::hash::FileHash;
use crate::provenance::Provenance;
use crate::taxyear::Jurisdiction;

/// A value read from a document, or the explicit statement that the documents do not show it.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Evidence<T> {
    Evidenced {
        value: T,
        provenance: Box<Provenance>,
    },
    NotEvidenced,
}

impl<T> Evidence<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Evidence::Evidenced { value, .. } => Some(value),
            Evidence::NotEvidenced => None,
        }
    }
}

/// A kind of document, by its stable id (stored in the vault). Packs declare the types they know;
/// the few named here are the ones the engine's own readers and tests refer to. Any other id a
/// pack declares becomes a type once the pack is loaded ([`DocumentType::register`]); an id
/// nothing declared reads as [`DocumentType::Other`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocumentType(&'static str);

/// Types declared by loaded packs: id → (label, jurisdiction). Process-wide and holding no user
/// data: only the names of document types.
type Registry = std::collections::BTreeMap<&'static str, (&'static str, Option<Jurisdiction>)>;
static REGISTERED: std::sync::RwLock<Option<Registry>> = std::sync::RwLock::new(None);

#[allow(non_upper_case_globals)]
impl DocumentType {
    // India
    pub const BankStatement: DocumentType = DocumentType("bank-statement");
    pub const InterestCertificate: DocumentType = DocumentType("interest-certificate");
    pub const Form16: DocumentType = DocumentType("form-16");
    pub const Form26As: DocumentType = DocumentType("form-26as");
    pub const AnnualInformationStatement: DocumentType = DocumentType("ais");
    pub const MutualFundCas: DocumentType = DocumentType("mf-cas");
    // United States
    pub const W2: DocumentType = DocumentType("w-2");
    pub const Form1099Int: DocumentType = DocumentType("1099-int");
    pub const Form1099Div: DocumentType = DocumentType("1099-div");
    pub const Form1099B: DocumentType = DocumentType("1099-b");
    pub const BrokerageStatement: DocumentType = DocumentType("brokerage-statement");
    // Canada
    pub const T4: DocumentType = DocumentType("t4");
    pub const T5: DocumentType = DocumentType("t5");
    /// Not yet sorted, or sorted as something no pack declares.
    pub const Other: DocumentType = DocumentType("other");

    /// The types the engine itself names.
    pub const ALL: [DocumentType; 14] = [
        DocumentType::BankStatement,
        DocumentType::InterestCertificate,
        DocumentType::Form16,
        DocumentType::Form26As,
        DocumentType::AnnualInformationStatement,
        DocumentType::MutualFundCas,
        DocumentType::W2,
        DocumentType::Form1099Int,
        DocumentType::Form1099Div,
        DocumentType::Form1099B,
        DocumentType::BrokerageStatement,
        DocumentType::T4,
        DocumentType::T5,
        DocumentType::Other,
    ];

    /// Stable id, stored in the vault.
    pub fn as_str(&self) -> &'static str {
        self.0
    }

    /// Declare a type a pack knows, with the label people see. Returns the type.
    pub fn register(id: &str, label: &str, jurisdiction: Option<Jurisdiction>) -> DocumentType {
        if let Some(t) = Self::ALL.into_iter().find(|t| t.0 == id) {
            return t;
        }
        let mut reg = REGISTERED.write().unwrap_or_else(|e| e.into_inner());
        let map = reg.get_or_insert_with(Default::default);
        if let Some((k, _)) = map.get_key_value(id) {
            let k = *k;
            // A newer pack may relabel a type; the id stays.
            map.insert(k, (Box::leak(label.into()), jurisdiction));
            return DocumentType(k);
        }
        let k: &'static str = Box::leak(id.into());
        map.insert(k, (Box::leak(label.into()), jurisdiction));
        DocumentType(k)
    }

    fn registered(id: &str) -> Option<(&'static str, &'static str, Option<Jurisdiction>)> {
        let reg = REGISTERED.read().unwrap_or_else(|e| e.into_inner());
        reg.as_ref()?
            .get_key_value(id)
            .map(|(k, (l, j))| (*k, *l, *j))
    }

    /// The type with this id: one the engine names or a pack declared, else `Other`.
    pub fn from_id(s: &str) -> DocumentType {
        Self::ALL
            .into_iter()
            .find(|t| t.as_str() == s)
            .or_else(|| Self::registered(s).map(|(k, _, _)| DocumentType(k)))
            .unwrap_or(DocumentType::Other)
    }

    /// Name shown to people: the pack's label when a pack declared it.
    pub fn label(&self) -> &'static str {
        if let Some((_, l, _)) = Self::registered(self.0) {
            return l;
        }
        match *self {
            DocumentType::BankStatement => "Bank statement",
            DocumentType::InterestCertificate => "Interest certificate",
            DocumentType::Form16 => "Form 16",
            DocumentType::Form26As => "Form 26AS",
            DocumentType::AnnualInformationStatement => "Annual Information Statement",
            DocumentType::MutualFundCas => "Mutual fund CAS",
            DocumentType::W2 => "Form W-2",
            DocumentType::Form1099Int => "Form 1099-INT",
            DocumentType::Form1099Div => "Form 1099-DIV",
            DocumentType::Form1099B => "Form 1099-B",
            DocumentType::BrokerageStatement => "Brokerage statement",
            DocumentType::T4 => "T4 slip",
            DocumentType::T5 => "T5 slip",
            _ => "Other document",
        }
    }

    /// The jurisdiction a form belongs to, when the form itself says so.
    pub fn jurisdiction(&self) -> Option<Jurisdiction> {
        if let Some((_, _, j)) = Self::registered(self.0) {
            if j.is_some() {
                return j;
            }
        }
        match *self {
            DocumentType::Form16
            | DocumentType::InterestCertificate
            | DocumentType::Form26As
            | DocumentType::AnnualInformationStatement
            | DocumentType::MutualFundCas => Some(Jurisdiction::India),
            DocumentType::W2
            | DocumentType::Form1099Int
            | DocumentType::Form1099Div
            | DocumentType::Form1099B => Some(Jurisdiction::UnitedStates),
            DocumentType::T4 | DocumentType::T5 => Some(Jurisdiction::Canada),
            _ => None,
        }
    }
}

/// What a document is: its type and the country it is from, when known. Statements and pay
/// slips exist everywhere; which pack reads one depends on both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Kind {
    pub doc_type: DocumentType,
    pub country: Option<Jurisdiction>,
}

impl From<DocumentType> for Kind {
    fn from(doc_type: DocumentType) -> Self {
        Kind {
            doc_type,
            country: doc_type.jurisdiction(),
        }
    }
}

impl From<(DocumentType, Option<Jurisdiction>)> for Kind {
    fn from((doc_type, country): (DocumentType, Option<Jurisdiction>)) -> Self {
        Kind {
            doc_type,
            country: country.or(doc_type.jurisdiction()),
        }
    }
}

impl std::fmt::Debug for DocumentType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DocumentType({})", self.0)
    }
}

impl Serialize for DocumentType {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for DocumentType {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(DocumentType::from_id(&s))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum AccountKind {
    Bank,
    Brokerage,
    Retirement,
    Card,
    Loan,
    Other,
}

impl AccountKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AccountKind::Bank => "bank",
            AccountKind::Brokerage => "brokerage",
            AccountKind::Retirement => "retirement",
            AccountKind::Card => "card",
            AccountKind::Loan => "loan",
            AccountKind::Other => "other",
        }
    }

    pub fn from_id(s: &str) -> AccountKind {
        match s {
            "bank" => AccountKind::Bank,
            "brokerage" => AccountKind::Brokerage,
            "retirement" => AccountKind::Retirement,
            "card" => AccountKind::Card,
            "loan" => AccountKind::Loan,
            _ => AccountKind::Other,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Institution {
    pub name: String,
    pub country: Jurisdiction,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Account {
    pub institution: Institution,
    pub kind: AccountKind,
    pub country: Jurisdiction,
    pub last4: Evidence<String>,
    pub opened: Evidence<NaiveDate>,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Period {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Document {
    pub file: FileHash,
    pub doc_type: DocumentType,
    pub institution: Evidence<Institution>,
    pub period: Evidence<Period>,
    pub pages: Option<u32>,
}
