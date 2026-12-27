//! Where every fact came from. A fact without provenance is not stored.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::hash::FileHash;

/// Which kind of engine produced a value.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum EngineKind {
    /// Direct parsing (text PDF, CSV, XLSX, OFX); no model involved.
    Parser,
    /// OS-provided engine (macOS Vision, Apple Foundation Models, Windows OCR).
    Host,
    /// Bundled llama.cpp runtime.
    Bundled,
    /// The user's own OpenAI-compatible endpoint.
    OpenAiCompat,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ModelRef {
    /// No model (direct parsing).
    None,
    /// A model whose weights we know by hash.
    Pinned { name: String, sha256: String },
    /// A model we only know by the name an endpoint reported (BYO endpoints).
    Unpinned { reported_name: String },
}

/// Axis-aligned box on a page, in PDF points from the top-left corner.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Region {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Location {
    /// 1-based page, optionally a box on it.
    Page { page: u32, region: Option<Region> },
    /// 1-based row of a sheet or delimited file, optionally a column.
    Row {
        sheet: Option<String>,
        row: u32,
        column: Option<String>,
    },
    /// The whole file (e.g. a document type decided from the file as a whole).
    File,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Provenance {
    pub file: FileHash,
    pub location: Location,
    pub engine: EngineKind,
    pub engine_version: String,
    pub model: ModelRef,
    /// Hash of the settings the engine ran with (prompt, schema, sampling...).
    pub settings_hash: String,
    pub extracted_at: DateTime<Utc>,
    pub confirmed_at: Option<DateTime<Utc>>,
}

impl Provenance {
    pub fn confirmed_by_user(&self) -> bool {
        self.confirmed_at.is_some()
    }

    pub fn is_pinned(&self) -> bool {
        !matches!(self.model, ModelRef::Unpinned { .. })
    }
}
