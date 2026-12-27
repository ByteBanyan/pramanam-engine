//! What each kind of document holds: the fields the reader looks for and the user may edit, and
//! the columns of its table, if it has one. The reader fills what is printed; anything left is
//! `not evidenced` until the user enters it.

use serde::{Deserialize, Serialize};

use crate::model::DocumentType;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FieldKind {
    /// An amount in the document's currency.
    Money,
    /// A code or name, kept as typed.
    Text,
    /// A calendar date.
    Date,
}

#[derive(Clone, Debug, Serialize)]
pub struct FieldSpec {
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocSchema {
    pub doc_type: DocumentType,
    pub fields: Vec<FieldSpec>,
    /// Columns of the transaction table, if this kind of document has one.
    pub table: Option<Vec<FieldSpec>>,
}

fn spec(id: &str, label: &str, kind: FieldKind) -> FieldSpec {
    FieldSpec {
        id: id.to_owned(),
        label: label.to_owned(),
        kind,
    }
}

/// The transaction table of a statement. Column ids match the stored transaction fields.
pub fn transaction_columns() -> Vec<FieldSpec> {
    vec![
        spec("date", "Date", FieldKind::Date),
        spec("description", "Description", FieldKind::Text),
        spec("debit", "Debit", FieldKind::Money),
        spec("credit", "Credit", FieldKind::Money),
        spec("balance", "Balance", FieldKind::Money),
    ]
}

/// A document no pack knows: no typed fields and no table (it is described generically).
pub fn generic(t: DocumentType) -> DocSchema {
    DocSchema {
        doc_type: t,
        fields: Vec::new(),
        table: None,
    }
}

/// A field id spelled out, for fields no pack labels.
pub fn label_of(field: &str) -> String {
    let s = field.replace('_', " ");
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}
