//! The vault: a folder the user chooses, holding a SQLite index and the content-addressed file
//! store. Everything Pramanam knows lives inside it, so the user can move, back up, sync, mirror
//! or encrypt the folder with their own tools. Pramanam does no encryption of its own.
//!
//! One vault per user (or per client, in Pro). Layout:
//!
//! ```text
//! <dir>/vault.db   SQLite index
//! <dir>/store/     content-addressed originals (see `store`)
//! ```

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::hash::FileHash;
use crate::sniff::FileKind;
use crate::store::{ContentStore, Put};

const SCHEMA_VERSION: i64 = 6;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("no vault at {0}")]
    Missing(PathBuf),
    #[error("{0} already has other files in it; choose an empty folder for a new vault")]
    NotEmpty(PathBuf),
    #[error("vault schema {found} is newer than this build supports ({supported})")]
    TooNew { found: i64, supported: i64 },
    #[error("no file {0} in this vault")]
    UnknownFile(FileHash),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Pdf(#[from] crate::pdf::PdfError),
    /// Something the user entered that cannot be used; the message says why.
    #[error("{0}")]
    Invalid(String),
}

/// How a file came out of another file in the vault.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DerivationKind {
    /// Extracted from an archive.
    Unzipped,
    /// Decrypted copy of a password-protected file.
    Unlocked,
}

impl DerivationKind {
    fn as_str(&self) -> &'static str {
        match self {
            DerivationKind::Unzipped => "unzipped",
            DerivationKind::Unlocked => "unlocked",
        }
    }

    fn from_db(s: &str) -> Result<Self, VaultError> {
        match s {
            "unzipped" => Ok(DerivationKind::Unzipped),
            "unlocked" => Ok(DerivationKind::Unlocked),
            other => Err(corrupt(format!("unknown derivation {other}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derivation {
    pub parent: FileHash,
    pub kind: DerivationKind,
    /// Path inside the archive, or how the file was unlocked (`remembered:<institution>`,
    /// `typed`). Never a password.
    pub detail: String,
    /// Engine and version that produced it, e.g. `pdfium chromium/8179`.
    pub engine: String,
    pub created_at: DateTime<Utc>,
}

/// A file as the vault knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub hash: FileHash,
    pub size: u64,
    pub kind: FileKind,
    pub added_at: DateTime<Utc>,
    /// Every name this content arrived under, first seen first.
    pub names: Vec<String>,
    /// Where this file came from, if Pramanam made it from another one.
    pub derived_from: Vec<Derivation>,
    /// Needs a password to open (stays true for the original after it is unlocked).
    pub locked: bool,
    /// Why it is locked or could not be processed, in plain words.
    pub note: Option<String>,
    /// The unlocked copy, if one has been made.
    pub unlocked_copy: Option<FileHash>,
    /// Files extracted from this one (archives).
    pub extracted: usize,
}

impl FileEntry {
    /// Locked and no unlocked copy yet: the user has to act.
    pub fn needs_password(&self) -> bool {
        self.locked && self.unlocked_copy.is_none()
    }
}

pub struct Vault {
    dir: PathBuf,
    pub(crate) db: Connection,
    store: ContentStore,
    /// Domain knowledge the vault reads and organizes with (none: generic only).
    pub(crate) packs: std::sync::Arc<crate::pack::Packs>,
}

impl Vault {
    pub fn exists(dir: &Path) -> bool {
        dir.join("vault.db").is_file()
    }

    /// Create a new vault in `dir` (which may exist but must not hold a vault).
    ///
    /// Opens it instead if it already is a vault. Refuses a folder that holds anything other than
    /// hidden files (`.DS_Store` and the like), so a vault never gets mixed into, say, Documents.
    pub fn create(dir: &Path) -> Result<Self, VaultError> {
        if Self::exists(dir) {
            return Self::open(dir);
        }
        if dir.is_dir() {
            for entry in std::fs::read_dir(dir)? {
                if !entry?.file_name().to_string_lossy().starts_with('.') {
                    return Err(VaultError::NotEmpty(dir.to_owned()));
                }
            }
        }
        std::fs::create_dir_all(dir)?;
        Self::open_inner(dir)
    }

    /// Open an existing vault.
    pub fn open(dir: &Path) -> Result<Self, VaultError> {
        if !Self::exists(dir) {
            return Err(VaultError::Missing(dir.to_owned()));
        }
        Self::open_inner(dir)
    }

    fn open_inner(dir: &Path) -> Result<Self, VaultError> {
        let db = Connection::open(dir.join("vault.db"))?;
        // Rollback journal, not WAL: the folder may be synced or mirrored by other tools, and a
        // lone `vault.db` copies more safely than a db + `-wal` + `-shm` trio.
        db.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = DELETE;")?;
        let store = ContentStore::open(dir.join("store"))?;
        migrate(&db, &store)?;
        Ok(Self {
            dir: dir.to_owned(),
            db,
            store,
            packs: Default::default(),
        })
    }

    /// Read and organize with these packs from now on.
    pub fn use_packs(&mut self, packs: std::sync::Arc<crate::pack::Packs>) {
        self.packs = packs;
    }

    pub fn packs(&self) -> &crate::pack::Packs {
        &self.packs
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn store(&self) -> &ContentStore {
        &self.store
    }

    /// Store one file as is (no unpacking or unlocking) and record the name it arrived under.
    /// Most callers want [`Vault::ingest`].
    pub fn add_file(&mut self, path: &Path) -> Result<Put, VaultError> {
        let put = self.store.put_file(path)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.record_file(&put, &name)?;
        Ok(put)
    }

    /// Index a stored object under `name`. Idempotent.
    pub(crate) fn record_file(&mut self, put: &Put, name: &str) -> Result<(), VaultError> {
        let kind = FileKind::of_file(&self.store.path_of(&put.hash))?;
        let now = Utc::now().to_rfc3339();
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO files (hash, size, added_at, kind) VALUES (?1, ?2, ?3, ?4)",
            params![put.hash.to_hex(), put.size as i64, now, kind.as_str()],
        )?;
        if !name.is_empty() {
            tx.execute(
                "INSERT OR IGNORE INTO file_names (hash, name, seen_at) VALUES (?1, ?2, ?3)",
                params![put.hash.to_hex(), name, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn record_derivation(
        &mut self,
        child: &FileHash,
        parent: &FileHash,
        kind: DerivationKind,
        detail: &str,
        engine: &str,
    ) -> Result<(), VaultError> {
        self.db.execute(
            "INSERT OR IGNORE INTO derivations (child, parent, kind, detail, engine, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                child.to_hex(),
                parent.to_hex(),
                kind.as_str(),
                detail,
                engine,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub(crate) fn set_status(
        &mut self,
        hash: &FileHash,
        locked: bool,
        note: Option<&str>,
    ) -> Result<(), VaultError> {
        self.db.execute(
            "INSERT INTO file_status (hash, locked, note, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(hash) DO UPDATE SET locked = ?2, note = ?3, updated_at = ?4",
            params![hash.to_hex(), locked, note, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub(crate) fn has_children(
        &self,
        parent: &FileHash,
        kind: DerivationKind,
    ) -> Result<bool, VaultError> {
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM derivations WHERE parent = ?1 AND kind = ?2)",
            params![parent.to_hex(), kind.as_str()],
            |r| r.get(0),
        )?)
    }

    pub fn file(&self, hash: &FileHash) -> Result<Option<FileEntry>, VaultError> {
        let row = self
            .db
            .query_row(
                "SELECT f.size, f.added_at, f.kind, s.locked, s.note
                 FROM files f LEFT JOIN file_status s ON s.hash = f.hash
                 WHERE f.hash = ?1",
                [hash.to_hex()],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<bool>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((size, added_at, kind, locked, note)) = row else {
            return Ok(None);
        };
        let unlocked_copy: Option<String> = self
            .db
            .query_row(
                "SELECT child FROM derivations WHERE parent = ?1 AND kind = 'unlocked' LIMIT 1",
                [hash.to_hex()],
                |r| r.get(0),
            )
            .optional()?;
        let extracted: i64 = self.db.query_row(
            "SELECT count(DISTINCT child) FROM derivations WHERE parent = ?1 AND kind = 'unzipped'",
            [hash.to_hex()],
            |r| r.get(0),
        )?;
        Ok(Some(FileEntry {
            hash: *hash,
            size: size as u64,
            kind: FileKind::from_db(&kind),
            added_at: parse_time(&added_at)?,
            names: self.names_of(hash)?,
            derived_from: self.derivations_of(hash)?,
            locked: locked.unwrap_or(false),
            note,
            unlocked_copy: unlocked_copy.map(|h| parse_hash(&h)).transpose()?,
            extracted: extracted as usize,
        }))
    }

    /// Every file, in the order it was added.
    pub fn files(&self) -> Result<Vec<FileEntry>, VaultError> {
        self.query_files("SELECT hash FROM files ORDER BY added_at, hash")
    }

    /// Documents the vault holds, as a person would count them: every stored file except ZIP
    /// archives (their contents count instead) and locked originals that have an unlocked copy
    /// (the pair counts once). Duplicates were never stored twice.
    pub fn document_count(&self) -> Result<usize, VaultError> {
        Ok(self
            .files()?
            .iter()
            .filter(|f| f.kind != FileKind::Zip && !(f.locked && f.unlocked_copy.is_some()))
            .count())
    }

    /// Files that still need a password.
    pub fn locked_files(&self) -> Result<Vec<FileEntry>, VaultError> {
        Ok(self
            .query_files(
                "SELECT f.hash FROM files f JOIN file_status s ON s.hash = f.hash
                 WHERE s.locked ORDER BY f.added_at, f.hash",
            )?
            .into_iter()
            .filter(FileEntry::needs_password)
            .collect())
    }

    /// Text that may name the file's institution: its names, and for files taken out of
    /// archives, the path inside the archive and the archive's own names (all the way up).
    pub fn hints_for(&self, hash: &FileHash) -> Result<Vec<String>, VaultError> {
        let mut out = Vec::new();
        let mut todo = vec![(*hash, 0u32)];
        while let Some((h, depth)) = todo.pop() {
            out.extend(self.names_of(&h)?);
            if depth >= 8 {
                continue;
            }
            for d in self.derivations_of(&h)? {
                if d.kind == DerivationKind::Unzipped {
                    out.push(d.detail);
                }
                todo.push((d.parent, depth + 1));
            }
        }
        out.dedup();
        Ok(out)
    }

    /// Resolve a unique hex prefix (as shown by `ls`) to a full hash.
    pub fn resolve_prefix(&self, prefix: &str) -> Result<Option<FileHash>, VaultError> {
        let mut stmt = self
            .db
            .prepare("SELECT hash FROM files WHERE hash LIKE ?1 || '%' LIMIT 2")?;
        let hits: Vec<String> = stmt
            .query_map([prefix.to_lowercase()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        match hits.as_slice() {
            [one] => Ok(Some(parse_hash(one)?)),
            _ => Ok(None),
        }
    }

    fn query_files(&self, sql: &str) -> Result<Vec<FileEntry>, VaultError> {
        let mut stmt = self.db.prepare(sql)?;
        let hashes: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        hashes
            .iter()
            .map(|h| {
                let hash = parse_hash(h)?;
                self.file(&hash)?
                    .ok_or_else(|| corrupt(format!("vanished {h}")))
            })
            .collect()
    }

    fn names_of(&self, hash: &FileHash) -> Result<Vec<String>, VaultError> {
        let mut stmt = self
            .db
            .prepare("SELECT name FROM file_names WHERE hash = ?1 ORDER BY seen_at, rowid")?;
        let names = stmt
            .query_map([hash.to_hex()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(names)
    }

    fn derivations_of(&self, child: &FileHash) -> Result<Vec<Derivation>, VaultError> {
        let mut stmt = self.db.prepare(
            "SELECT parent, kind, detail, engine, created_at FROM derivations
             WHERE child = ?1 ORDER BY created_at, rowid",
        )?;
        let rows: Vec<(String, String, String, String, String)> = stmt
            .query_map([child.to_hex()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(|(parent, kind, detail, engine, at)| {
                Ok(Derivation {
                    parent: parse_hash(&parent)?,
                    kind: DerivationKind::from_db(&kind)?,
                    detail,
                    engine,
                    created_at: parse_time(&at)?,
                })
            })
            .collect()
    }
}

fn migrate(db: &Connection, store: &ContentStore) -> Result<(), VaultError> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(VaultError::TooNew {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    if version < 1 {
        db.execute_batch(
            "BEGIN;
             CREATE TABLE files (
                 hash     TEXT PRIMARY KEY,
                 size     INTEGER NOT NULL,
                 added_at TEXT NOT NULL
             );
             CREATE TABLE file_names (
                 hash    TEXT NOT NULL REFERENCES files(hash),
                 name    TEXT NOT NULL,
                 seen_at TEXT NOT NULL,
                 UNIQUE (hash, name)
             );
             PRAGMA user_version = 1;
             COMMIT;",
        )?;
    }
    if version < 2 {
        db.execute_batch(
            "BEGIN;
             ALTER TABLE files ADD COLUMN kind TEXT NOT NULL DEFAULT 'other';
             CREATE TABLE derivations (
                 child      TEXT NOT NULL REFERENCES files(hash),
                 parent     TEXT NOT NULL REFERENCES files(hash),
                 kind       TEXT NOT NULL,
                 detail     TEXT NOT NULL,
                 engine     TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 UNIQUE (child, parent, kind, detail)
             );
             CREATE INDEX derivations_parent ON derivations(parent, kind);
             CREATE TABLE file_status (
                 hash       TEXT PRIMARY KEY REFERENCES files(hash),
                 locked     INTEGER NOT NULL,
                 note       TEXT,
                 updated_at TEXT NOT NULL
             );",
        )?;
        // Backfill kinds from the stored bytes.
        let hashes: Vec<String> = db
            .prepare("SELECT hash FROM files")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for h in hashes {
            let kind = FileKind::of_file(&store.path_of(&parse_hash(&h)?))?;
            db.execute(
                "UPDATE files SET kind = ?1 WHERE hash = ?2",
                params![kind.as_str(), h],
            )?;
        }
        db.execute_batch("PRAGMA user_version = 2; COMMIT;")?;
    }
    if version < 3 {
        // Documents read from the files, their facts with provenance, and what the user taught.
        db.execute_batch(&format!(
            "BEGIN; {} PRAGMA user_version = 3; COMMIT;",
            crate::library::SCHEMA_V3
        ))?;
    }
    if version < 4 {
        // What the user said and entered, kept apart from what was read.
        db.execute_batch(&format!(
            "BEGIN; {} PRAGMA user_version = 4; COMMIT;",
            crate::library::SCHEMA_V4
        ))?;
    }
    if version < 5 {
        // What any document says, generically: kind, summary, issue date, people, references,
        // labelled values and tables.
        db.execute_batch(&format!(
            "BEGIN; {} PRAGMA user_version = 5; COMMIT;",
            crate::library::SCHEMA_V5
        ))?;
    }
    if version < 6 {
        // Page text and the search index (full text + vectors).
        db.execute_batch(&format!(
            "BEGIN; {} PRAGMA user_version = 6; COMMIT;",
            crate::library::SCHEMA_V6
        ))?;
    }
    Ok(())
}

fn parse_hash(h: &str) -> Result<FileHash, VaultError> {
    h.parse().map_err(|_| corrupt(format!("bad hash {h}")))
}

fn parse_time(s: &str) -> Result<DateTime<Utc>, VaultError> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|_| corrupt(format!("bad timestamp {s}")))
}

pub(crate) fn corrupt(msg: String) -> VaultError {
    VaultError::Db(rusqlite::Error::InvalidColumnType(
        0,
        msg,
        rusqlite::types::Type::Text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_dedupe_and_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("vault");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let a = src.join("jan.csv");
        let b = src.join("jan-copy.csv");
        std::fs::write(&a, "date,amount\n2024-01-02,100.00\n").unwrap();
        std::fs::write(&b, "date,amount\n2024-01-02,100.00\n").unwrap();

        {
            let mut v = Vault::create(&dir).unwrap();
            assert!(v.add_file(&a).unwrap().new);
            assert!(!v.add_file(&b).unwrap().new);
            let files = v.files().unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].names, vec!["jan.csv", "jan-copy.csv"]);
        }

        // A copied folder is a working vault: nothing ties it to this machine.
        let copy = tmp.path().join("copy");
        std::fs::create_dir_all(copy.join("store")).unwrap();
        std::fs::copy(dir.join("vault.db"), copy.join("vault.db")).unwrap();
        let again = Vault::open(&copy).unwrap();
        assert_eq!(again.files().unwrap().len(), 1);
    }

    #[test]
    fn create_refuses_a_folder_with_other_files() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".DS_Store"), "x").unwrap();
        assert!(Vault::create(tmp.path()).is_ok(), "hidden files are fine");

        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("notes.txt"), "x").unwrap();
        assert!(matches!(
            Vault::create(other.path()),
            Err(VaultError::NotEmpty(_))
        ));
    }

    #[test]
    fn open_missing_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(
            Vault::open(tmp.path()),
            Err(VaultError::Missing(_))
        ));
    }
}
