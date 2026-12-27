//! What any document says, with no domain knowledge: its kind in plain words, a summary, the
//! date it was issued, the people and reference numbers on it, its labelled values and its
//! tables. Read by the model on every document; packs add typed meaning on top.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocMeta {
    /// What the document is, as a person would say it ("savings account statement").
    pub kind: Option<String>,
    /// One or two plain sentences about the document.
    pub summary: Option<String>,
    /// The issue date as printed, and as a date when it could be parsed.
    pub document_date: Option<String>,
    pub issued: Option<chrono::NaiveDate>,
    pub people: Vec<Person>,
    /// Labelled identifiers: account, customer ID, IFSC, PAN, policy, invoice numbers.
    pub references: Vec<Labelled>,
    /// Every other labelled value, as printed.
    pub fields: Vec<Labelled>,
    pub tables: Vec<Table>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub name: String,
    pub role: Option<String>,
    pub page: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Labelled {
    pub label: String,
    pub value: String,
    pub page: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Table {
    pub page: u32,
    pub title: Option<String>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl DocMeta {
    pub fn is_empty(&self) -> bool {
        *self == DocMeta::default()
    }
}
