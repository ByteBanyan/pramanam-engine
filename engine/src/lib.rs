//! Pramanam engine: pipeline stages, data model, engines and vault.
//!
//! Usable without the UI. The `pramanam` command-line tool is a thin layer over this crate.
//! Rules that shape this crate :
//! - originals are immutable and content-addressed ([`store`]);
//! - every fact carries [`provenance`];
//! - a value missing from a document is [`model::Evidence::NotEvidenced`], never guessed;
//! - arithmetic, dates and tax-year assignment are plain code ([`amount`], [`taxyear`]).
//!
//! No global state: every handle that holds user data is a value the caller owns
//! (one [`vault::Vault`] per tenant).

/// Judge documents: balance and arithmetic checks, checking each model value against the page
/// text, and choosing between the rules' and the model's rows. Off by design: the model extracts, Pramanam does not judge a document. Kept for later.
pub const DOCUMENT_CHECKS: bool = false;

pub mod amount;
pub mod apple;
pub mod ask;
pub mod engine;
pub mod export;
pub mod external;
pub mod hash;
pub mod inbox;
pub mod index;
pub mod ingest;
pub mod insights;
pub mod library;
pub mod llama;
pub mod memory;
pub mod meta;
pub mod model;
pub mod modelread;
pub mod models;
pub mod naming;
pub mod pack;
pub mod pdf;
pub mod platform;
pub mod provenance;
pub mod read;
pub mod schema;
#[cfg(feature = "keychain")]
pub mod secrets;
pub mod sniff;
pub mod store;
pub mod taxyear;
pub mod twin;
pub mod unlock;
pub mod vault;
pub mod vision;
#[cfg(windows)]
mod win;
