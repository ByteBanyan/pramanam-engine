//! Ingest: Inbox → Unpack → Unlock. Takes files and folders the user dropped, stores every
//! original once, expands archives (recursively) and opens password-protected PDFs.
//!
//! Originals are never changed: an archive stays in the vault and each extracted file is stored
//! as its own object linked back to it; a locked PDF stays as proof and its unlocked copy is
//! linked back the same way.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use crate::hash::FileHash;
use crate::inbox;
use crate::pdf::{LockState, Pdf};
use crate::sniff::FileKind;
use crate::unlock::{Candidate, PasswordPolicy, PasswordSource};
use crate::vault::{DerivationKind, Vault, VaultError};

/// Guards against archives that expand without bound (zip bombs) or nest forever.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Archives inside archives, counting the outer one as depth 1.
    pub max_depth: u32,
    /// Entries taken from all archives of one ingest.
    pub max_entries: usize,
    /// Largest single extracted file.
    pub max_entry_bytes: u64,
    /// All extracted bytes of one ingest.
    pub max_total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 4,
            max_entries: 20_000,
            max_entry_bytes: 512 * 1024 * 1024,
            max_total_bytes: 8 * 1024 * 1024 * 1024,
        }
    }
}

/// What one ingest did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Files the user gave that the vault did not have.
    pub added: usize,
    /// Files the user gave that were already in the vault.
    pub duplicates: usize,
    /// New files taken out of archives.
    pub extracted: usize,
    /// PDFs unlocked during this ingest.
    pub unlocked: usize,
    /// Locked files no known password opens. Ask the user for these.
    pub needs_password: Vec<FileHash>,
    /// Things that could not be done, in plain words.
    pub problems: Vec<String>,
}

pub struct Ingest<'a> {
    vault: &'a mut Vault,
    passwords: &'a dyn PasswordPolicy,
    limits: Limits,
    /// Folders the current original was dropped from: hints for recognising its institution.
    origin_hints: Vec<String>,
    pdf: Option<&'static Pdf>,
    entries_seen: usize,
    bytes_seen: u64,
    report: Report,
}

impl Vault {
    /// Take in files and folders: store, unpack, unlock. `passwords` decides which passwords may
    /// be tried on each locked PDF.
    pub fn ingest(
        &mut self,
        paths: &[PathBuf],
        passwords: &dyn PasswordPolicy,
        limits: Limits,
    ) -> Result<Report, VaultError> {
        log::info!("ingest: {} path(s)", paths.len());
        let mut job = Ingest::new(self, passwords, limits);
        for root in paths {
            log::debug!("ingest: from {}", root.display());
            let files = match inbox::collect_files(std::slice::from_ref(root)) {
                Ok(f) => f,
                Err(e) => {
                    job.problem(format!("{}: {e}", root.display()));
                    continue;
                }
            };
            log::info!(
                "ingest: {} file(s) found under one dropped path",
                files.len()
            );
            for f in files {
                if let Err(e) = job.take_original(&f) {
                    log::error!("ingest: {}: {e}", f.display());
                    job.problem(format!("{}: {e}", f.display()));
                }
            }
        }
        let r = &job.report;
        log::info!(
            "ingest done: added {} duplicates {} extracted {} unlocked {} needs-password {} problems {}",
            r.added,
            r.duplicates,
            r.extracted,
            r.unlocked,
            r.needs_password.len(),
            r.problems.len()
        );
        Ok(job.report)
    }

    /// Try `password` on a locked file. On success the unlocked copy is stored and linked;
    /// returns whether it worked. The caller decides whether to remember the password.
    pub fn unlock_with_password(
        &mut self,
        hash: &FileHash,
        password: &str,
    ) -> Result<bool, VaultError> {
        self.unlock_with(
            hash,
            Candidate {
                password: password.to_owned(),
                source: PasswordSource::Typed,
            },
        )
    }

    /// Try one specific candidate (e.g. the password saved for the institution the user chose).
    pub fn unlock_with(
        &mut self,
        hash: &FileHash,
        candidate: Candidate,
    ) -> Result<bool, VaultError> {
        if self.file(hash)?.is_none() {
            return Err(VaultError::UnknownFile(*hash));
        }
        let how = candidate.source.label();
        let candidate = vec![candidate];
        let mut job = Ingest::new(self, &candidate, Limits::default());
        job.require_pdf()?;
        let ok = job.try_unlock(hash)?.is_some();
        log::info!(
            "unlock {} with {how}: {}",
            short(hash),
            if ok { "opened" } else { "wrong password" }
        );
        Ok(ok)
    }

    /// Try `passwords` again on every file still locked (e.g. after a password was saved).
    pub fn retry_locked(&mut self, passwords: &dyn PasswordPolicy) -> Result<Report, VaultError> {
        let locked: Vec<FileHash> = self.locked_files()?.iter().map(|f| f.hash).collect();
        let mut job = Ingest::new(self, passwords, Limits::default());
        job.require_pdf()?;
        for h in locked {
            if job.try_unlock(&h)?.is_none() {
                job.report.needs_password.push(h);
            }
        }
        Ok(job.report)
    }
}

impl<'a> Ingest<'a> {
    fn new(vault: &'a mut Vault, passwords: &'a dyn PasswordPolicy, limits: Limits) -> Self {
        Self {
            vault,
            passwords,
            limits,
            origin_hints: Vec::new(),
            pdf: None,
            entries_seen: 0,
            bytes_seen: 0,
            report: Report::default(),
        }
    }

    fn problem(&mut self, msg: String) {
        log::warn!("problem: {msg}");
        if !self.report.problems.contains(&msg) {
            self.report.problems.push(msg);
        }
    }

    fn require_pdf(&mut self) -> Result<&'static Pdf, VaultError> {
        if let Some(p) = self.pdf {
            return Ok(p);
        }
        let p = Pdf::get().inspect_err(|e| log::error!("PDFium: {e}"))?;
        log::debug!("PDFium ready: {}", p.version());
        self.pdf = Some(p);
        Ok(p)
    }

    fn take_original(&mut self, path: &Path) -> Result<(), VaultError> {
        let put = self.vault.store().put_file(path)?;
        let name = file_name(path);
        self.vault.record_file(&put, &name)?;
        // The two folders above the file often name the bank ("Statements/Aranya Bank/...").
        self.origin_hints = path
            .ancestors()
            .skip(1)
            .take(2)
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        log::info!(
            "stored {} ({} bytes, {})",
            short(&put.hash),
            put.size,
            if put.new { "new" } else { "already in vault" }
        );
        log::debug!("stored {} from {}", short(&put.hash), path.display());
        if put.new {
            self.report.added += 1;
        } else {
            self.report.duplicates += 1;
        }
        self.process(&put.hash, 0)
    }

    /// Unpack or unlock a stored file, as its kind calls for. Safe to repeat.
    fn process(&mut self, hash: &FileHash, depth: u32) -> Result<(), VaultError> {
        let entry = self
            .vault
            .file(hash)?
            .ok_or(VaultError::UnknownFile(*hash))?;
        log::debug!(
            "process {} kind {} depth {depth}",
            short(hash),
            entry.kind.as_str()
        );
        match entry.kind {
            FileKind::Zip => {
                if depth >= self.limits.max_depth {
                    let msg = format!(
                        "archives nested deeper than {} levels are left packed",
                        self.limits.max_depth
                    );
                    self.vault.set_status(hash, false, Some(&msg))?;
                    self.problem(format!("{}: {msg}", display_name(&entry.names)));
                    return Ok(());
                }
                if !self.vault.has_children(hash, DerivationKind::Unzipped)? {
                    self.unpack(hash, &display_name(&entry.names))?;
                }
                // Children may themselves be archives or locked PDFs, even on a repeat.
                let children: Vec<FileHash> = self.children(hash)?;
                for c in children {
                    self.process(&c, depth + 1)?;
                }
            }
            FileKind::Pdf => {
                if entry.unlocked_copy.is_some() {
                    return Ok(());
                }
                let pdf = match self.require_pdf() {
                    Ok(p) => p,
                    Err(e) => {
                        self.problem(format!("PDF checks skipped: {e}"));
                        return Ok(());
                    }
                };
                let bytes = std::fs::read(self.vault.store().path_of(hash))?;
                let state = pdf.lock_state(&bytes);
                log::info!(
                    "pdf {}: {:?}",
                    short(hash),
                    state.as_ref().map_err(|e| e.to_string())
                );
                match state {
                    Ok(LockState::Open) => {}
                    Ok(LockState::Locked) => {
                        if self.try_unlock(hash)?.is_some() {
                            self.report.unlocked += 1;
                        } else {
                            self.report.needs_password.push(*hash);
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        self.vault.set_status(hash, false, Some(&msg))?;
                        self.problem(format!("{}: {msg}", display_name(&entry.names)));
                    }
                }
            }
            FileKind::Other => {}
        }
        Ok(())
    }

    fn children(&self, parent: &FileHash) -> Result<Vec<FileHash>, VaultError> {
        let mut stmt = self.vault.db.prepare(
            "SELECT DISTINCT child FROM derivations WHERE parent = ?1 AND kind = 'unzipped'
             ORDER BY rowid",
        )?;
        let rows: Vec<String> = stmt
            .query_map([parent.to_hex()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        rows.iter()
            .map(|h| h.parse().map_err(|_| VaultError::UnknownFile(*parent)))
            .collect()
    }

    fn unpack(&mut self, hash: &FileHash, archive_name: &str) -> Result<(), VaultError> {
        let file = BufReader::new(File::open(self.vault.store().path_of(hash))?);
        let mut zip = match zip::ZipArchive::new(file) {
            Ok(z) => z,
            Err(e) => {
                let msg = format!("not a readable ZIP: {e}");
                self.vault.set_status(hash, false, Some(&msg))?;
                self.problem(format!("{archive_name}: {msg}"));
                return Ok(());
            }
        };
        let engine = "zip 2 (Rust)";
        let mut locked_entries = 0usize;
        for i in 0..zip.len() {
            if self.entries_seen >= self.limits.max_entries {
                self.problem(format!(
                    "{archive_name}: stopped after {} archive entries",
                    self.limits.max_entries
                ));
                break;
            }
            let entry = match zip.by_index(i) {
                Ok(e) => e,
                Err(zip::result::ZipError::UnsupportedArchive(msg))
                    if msg.to_lowercase().contains("password") =>
                {
                    locked_entries += 1;
                    continue;
                }
                Err(e) => {
                    self.problem(format!("{archive_name}: entry {i}: {e}"));
                    continue;
                }
            };
            if entry.encrypted() {
                locked_entries += 1;
                continue;
            }
            let path = entry.name().to_owned();
            if entry.is_dir() || skip_entry(&path) {
                continue;
            }
            self.entries_seen += 1;
            if entry.size() > self.limits.max_entry_bytes {
                self.problem(format!("{archive_name}: {path} is too large to extract"));
                continue;
            }
            let budget = self
                .limits
                .max_entry_bytes
                .min(self.limits.max_total_bytes.saturating_sub(self.bytes_seen));
            let put = match self.vault.store().put_reader(Capped::new(entry, budget)) {
                Ok(p) => p,
                Err(e) if e.kind() == io::ErrorKind::FileTooLarge => {
                    self.problem(format!(
                        "{archive_name}: {path} expands beyond the size limit; not extracted"
                    ));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            self.bytes_seen += put.size;
            let leaf = path.rsplit('/').next().unwrap_or(&path).to_owned();
            self.vault.record_file(&put, &leaf)?;
            self.vault.record_derivation(
                &put.hash,
                hash,
                DerivationKind::Unzipped,
                &path,
                engine,
            )?;
            log::info!("extracted {} from {}", short(&put.hash), short(hash));
            if put.new {
                self.report.extracted += 1;
            }
        }
        if locked_entries > 0 {
            let msg = format!(
                "{locked_entries} password-protected entries; ZIP passwords are not supported yet"
            );
            self.vault.set_status(hash, true, Some(&msg))?;
            self.problem(format!("{archive_name}: {msg}"));
        }
        Ok(())
    }

    /// Try every candidate password on a locked PDF. Returns the unlocked copy's hash.
    fn try_unlock(&mut self, hash: &FileHash) -> Result<Option<FileHash>, VaultError> {
        let pdf = self.require_pdf()?;
        let bytes = std::fs::read(self.vault.store().path_of(hash))?;
        if pdf.lock_state(&bytes)? == LockState::Open {
            return Ok(None);
        }
        self.vault
            .set_status(hash, true, Some("password-protected PDF"))?;
        let mut hints = self.vault.hints_for(hash)?;
        hints.extend(self.origin_hints.iter().cloned());
        let candidates = self.passwords.candidates_for(&hints);
        // Sources only (e.g. `remembered:Aranya`), never the passwords themselves.
        log::info!(
            "locked {}: trying [{}]",
            short(hash),
            candidates
                .iter()
                .map(|c| c.source.label())
                .collect::<Vec<_>>()
                .join(", ")
        );
        for c in candidates {
            let Some(open) = pdf.unlock(&bytes, &c.password)? else {
                continue;
            };
            let put = self.vault.store().put_bytes(&open)?;
            let names = self.vault.file(hash)?.map(|f| f.names).unwrap_or_default();
            self.vault.record_file(&put, &display_name(&names))?;
            self.vault.record_derivation(
                &put.hash,
                hash,
                DerivationKind::Unlocked,
                &c.source.label(),
                pdf.version(),
            )?;
            return Ok(Some(put.hash));
        }
        Ok(None)
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn display_name(names: &[String]) -> String {
    names.first().cloned().unwrap_or_else(|| "(unnamed)".into())
}

/// macOS resource forks and hidden files are not documents.
fn skip_entry(path: &str) -> bool {
    path.starts_with("__MACOSX/")
        || path
            .split('/')
            .any(|part| part.starts_with('.') && !part.is_empty())
}

/// A reader that fails with `FileTooLarge` instead of yielding more than `cap` bytes, so a
/// lying archive header cannot make us store a truncated or endless file.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R> Capped<R> {
    fn new(inner: R, cap: u64) -> Self {
        Self { inner, left: cap }
    }
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            // Allow a clean EOF exactly at the cap; anything more is too large.
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => Err(io::Error::new(io::ErrorKind::FileTooLarge, "size limit")),
            };
        }
        let max = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..max])?;
        self.left -= n as u64;
        Ok(n)
    }
}

/// First 12 hex digits, as `pramanam ls` shows them.
fn short(h: &FileHash) -> String {
    h.to_hex()[..12].to_owned()
}
