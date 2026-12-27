//! The search index: each document as chunks of text (a card with what was read, then its pages),
//! kept in SQLite full-text search and, when the search model is present, as vectors. Search
//! combines both by rank. Everything stays in the vault.

use std::collections::{BTreeMap, HashMap};

use rusqlite::params;
use serde::Serialize;

use crate::engine::Engine;
use crate::hash::FileHash;
use crate::library::DocRecord;
use crate::vault::{Vault, VaultError};

/// Characters per page chunk (about 300 tokens), and how much consecutive chunks share.
const CHUNK: usize = 1200;
const OVERLAP: usize = 200;

/// Qwen3-Embedding expects queries (not documents) to carry an instruction.
const QUERY_INSTRUCTION: &str = "Instruct: Given a question about a person's own documents, retrieve passages that answer it\nQuery: ";

#[derive(Clone, Debug)]
pub struct Chunk {
    /// 0 for the document's card (what was read), else the page.
    pub page: u32,
    pub text: String,
}

/// One document's chunks, ready to embed without holding the vault.
pub struct IndexJob {
    pub hash: FileHash,
    read_at: String,
    title: String,
    chunks: Vec<Chunk>,
}

pub struct IndexOutcome {
    vectors: Vec<Option<Vec<f32>>>,
    model: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub hash: String,
    pub page: u32,
    pub text: String,
    pub score: f32,
}

impl IndexJob {
    /// Embed the chunks (title + text), if there is an embedder.
    pub fn run(
        &self,
        embedder: Option<&(dyn Engine + Send + Sync)>,
        model: Option<&str>,
    ) -> IndexOutcome {
        let Some(e) = embedder else {
            return IndexOutcome {
                vectors: vec![None; self.chunks.len()],
                model: None,
            };
        };
        let mut failed = 0;
        let vectors = self
            .chunks
            .iter()
            .map(|c| match e.embed(&format!("{}\n{}", self.title, c.text)) {
                Ok(v) => Some(normalise(v)),
                Err(err) => {
                    failed += 1;
                    if failed == 1 {
                        log::warn!(
                            "index {}: embedding failed: {err}",
                            &self.hash.to_hex()[..12]
                        );
                    }
                    None
                }
            })
            .collect();
        IndexOutcome {
            vectors,
            model: (failed == 0).then(|| model.unwrap_or("embedder").to_owned()),
        }
    }
}

fn normalise(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

/// Page text in overlapping windows, cut at line ends where possible.
pub fn split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut start = 0;
    while start < chars.len() {
        let mut end = (start + CHUNK).min(chars.len());
        if end < chars.len() {
            if let Some(nl) = chars[start + CHUNK / 2..end]
                .iter()
                .rposition(|c| *c == '\n')
            {
                end = start + CHUNK / 2 + nl + 1;
            }
        }
        let piece: String = chars[start..end].iter().collect();
        if !piece.trim().is_empty() {
            out.push(piece.trim().to_owned());
        }
        if end == chars.len() {
            break;
        }
        start = end.saturating_sub(OVERLAP).max(start + 1);
    }
    out
}

impl Vault {
    /// Documents whose index is missing, older than their reading, or made without the search
    /// model when it is now present.
    pub fn unindexed(&self, model: Option<&str>) -> Result<Vec<FileHash>, VaultError> {
        let mut stmt = self.db.prepare(
            "SELECT d.hash FROM documents d LEFT JOIN indexed i ON i.hash = d.hash
             WHERE i.hash IS NULL OR i.read_at != d.read_at
                OR (?1 IS NOT NULL AND (i.model IS NULL OR i.model != ?1))
             ORDER BY d.read_at",
        )?;
        let rows: Vec<String> = stmt
            .query_map([model], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        rows.iter().map(|h| crate::library::parse_hash(h)).collect()
    }

    pub fn index_job(&self, hash: &FileHash, name: &str) -> Result<IndexJob, VaultError> {
        let doc = self.document(hash)?.ok_or(VaultError::UnknownFile(*hash))?;
        let mut chunks = vec![Chunk {
            page: 0,
            text: self.card(&doc, name)?,
        }];
        let mut stmt = self
            .db
            .prepare("SELECT page, text FROM page_text WHERE hash = ?1 ORDER BY page")?;
        let pages: Vec<(u32, String)> = stmt
            .query_map([hash.to_hex()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (page, text) in pages {
            for piece in split(&text) {
                chunks.push(Chunk { page, text: piece });
            }
        }
        Ok(IndexJob {
            hash: *hash,
            read_at: doc.read_at.clone(),
            title: name.to_owned(),
            chunks,
        })
    }

    /// What was read about a document, as text to search.
    fn card(&self, d: &DocRecord, name: &str) -> Result<String, VaultError> {
        let mut lines = vec![format!("Document: {name}")];
        let what = d
            .kind
            .clone()
            .unwrap_or_else(|| d.doc_type.label().to_owned());
        lines.push(format!("Kind: {what}"));
        if let Some(i) = &d.institution {
            lines.push(format!("From: {i}"));
        }
        if let Some(l) = &d.account_last4 {
            lines.push(format!("Account ending: {l}"));
        }
        if let Some((a, b)) = d.period {
            lines.push(format!("Period: {a} to {b}"));
        }
        if let Some(i) = d.issued {
            lines.push(format!("Issued: {i}"));
        }
        if let Some(t) = d.tax_year() {
            lines.push(format!("Tax year: {t}"));
        }
        if let Some(s) = &d.summary {
            lines.push(format!("Summary: {s}"));
        }
        for f in self.facts(&d.hash)? {
            if let Some(v) = f.value.as_ref().or(Some(&f.printed)) {
                if !matches!(f.field.as_str(), "institution" | "account_last4" | "period") {
                    lines.push(format!("{}: {v}", f.label));
                }
            }
        }
        if let Some(m) = self.meta(&d.hash)? {
            for p in &m.people {
                lines.push(match &p.role {
                    Some(r) => format!("{r}: {}", p.name),
                    None => format!("Person: {}", p.name),
                });
            }
            for x in m.references.iter().chain(&m.fields) {
                lines.push(format!("{}: {}", x.label, x.value));
            }
        }
        Ok(lines.join("\n"))
    }

    pub fn finish_index(&mut self, job: &IndexJob, out: IndexOutcome) -> Result<(), VaultError> {
        let h = job.hash.to_hex();
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO chunks_fts(chunks_fts, rowid, text)
             SELECT 'delete', id, text FROM chunks WHERE hash = ?1",
            [&h],
        )?;
        tx.execute("DELETE FROM chunks WHERE hash = ?1", [&h])?;
        for (i, (c, v)) in job.chunks.iter().zip(&out.vectors).enumerate() {
            tx.execute(
                "INSERT INTO chunks (hash, seq, page, text, vector) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![h, i as i64, c.page, c.text, v.as_ref().map(|v| to_blob(v))],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO chunks_fts(rowid, text) VALUES (?1, ?2)",
                params![id, c.text],
            )?;
        }
        tx.execute(
            "INSERT INTO indexed (hash, read_at, model) VALUES (?1, ?2, ?3)
             ON CONFLICT(hash) DO UPDATE SET read_at = ?2, model = ?3",
            params![h, job.read_at, out.model],
        )?;
        tx.commit()?;
        log::info!(
            "index {}: {} chunk(s){}",
            &h[..12],
            job.chunks.len(),
            if out.model.is_some() {
                " with vectors"
            } else {
                ", text only"
            }
        );
        Ok(())
    }

    /// Drop index entries of documents that are gone.
    pub fn prune_index(&self) -> Result<(), VaultError> {
        self.db.execute_batch(
            "INSERT INTO chunks_fts(chunks_fts, rowid, text)
               SELECT 'delete', id, text FROM chunks
               WHERE hash NOT IN (SELECT hash FROM documents);
             DELETE FROM chunks WHERE hash NOT IN (SELECT hash FROM documents);
             DELETE FROM indexed WHERE hash NOT IN (SELECT hash FROM documents);",
        )?;
        Ok(())
    }

    /// The best chunks for a question: full-text and vector ranks fused (reciprocal rank).
    /// `query_vector` comes from the search model, if present (see [`query_text`]).
    pub fn search(
        &self,
        question: &str,
        query_vector: Option<&[f32]>,
        limit: usize,
    ) -> Result<Vec<Hit>, VaultError> {
        let mut score: HashMap<i64, f32> = HashMap::new();
        let words: Vec<String> = question
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2)
            .map(|w| format!("\"{}\"", w.to_lowercase()))
            .collect();
        if !words.is_empty() {
            let mut stmt = self.db.prepare(
                "SELECT rowid FROM chunks_fts WHERE chunks_fts MATCH ?1 ORDER BY rank LIMIT 40",
            )?;
            let ids: Vec<i64> = stmt
                .query_map([words.join(" OR ")], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for (rank, id) in ids.into_iter().enumerate() {
                *score.entry(id).or_default() += 1.0 / (60.0 + rank as f32);
            }
        }
        if let Some(q) = query_vector {
            let mut stmt = self
                .db
                .prepare("SELECT id, vector FROM chunks WHERE vector IS NOT NULL")?;
            let mut sims: Vec<(i64, f32)> = stmt
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?
                .filter_map(Result::ok)
                .map(|(id, b)| (id, from_blob(&b)))
                // Vectors from another search model (until re-indexed) are not comparable.
                .filter(|(_, v)| v.len() == q.len())
                .map(|(id, v)| (id, v.iter().zip(q).map(|(a, b)| a * b).sum::<f32>()))
                .collect();
            sims.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (rank, (id, _)) in sims.into_iter().take(40).enumerate() {
                *score.entry(id).or_default() += 1.0 / (60.0 + rank as f32);
            }
        }
        let mut ranked: Vec<(i64, f32)> = score.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut out = Vec::new();
        let mut per_doc: BTreeMap<String, usize> = BTreeMap::new();
        for (id, s) in ranked {
            let (hash, page, text): (String, u32, String) = self.db.query_row(
                "SELECT hash, page, text FROM chunks WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            // At most three chunks from one document, so others get a say.
            let n = per_doc.entry(hash.clone()).or_default();
            if *n >= 3 {
                continue;
            }
            *n += 1;
            out.push(Hit {
                hash,
                page,
                text,
                score: s,
            });
            if out.len() == limit {
                break;
            }
        }
        Ok(out)
    }
}

impl Vault {
    /// A document's name: made from what was read, or its original file name.
    pub fn document_file_name(&self, hash: &FileHash) -> Result<String, VaultError> {
        let original = self
            .file(hash)?
            .and_then(|f| f.names.first().cloned())
            .unwrap_or_else(|| hash.to_hex()[..12].to_owned());
        Ok(crate::naming::file_name(
            self.document(hash)?.as_ref(),
            &original,
        ))
    }

    /// Index every document that needs it, one after another (for the CLI and tests; the app
    /// embeds without holding the vault).
    pub fn index_all(
        &mut self,
        embedder: Option<&(dyn Engine + Send + Sync)>,
        model: Option<&str>,
    ) -> Result<usize, VaultError> {
        self.prune_index()?;
        let todo = self.unindexed(model)?;
        for h in &todo {
            let name = self.document_file_name(h)?;
            let job = self.index_job(h, &name)?;
            let out = job.run(embedder, model);
            self.finish_index(&job, out)?;
        }
        Ok(todo.len())
    }
}

/// The text to embed for a question.
pub fn query_text(question: &str) -> String {
    format!("{QUERY_INSTRUCTION}{question}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_pages_split_with_overlap() {
        let text: String = (0..200)
            .map(|i| format!("line {i} of the page\n"))
            .collect();
        let parts = split(&text);
        assert!(parts.len() >= 3);
        assert!(parts.iter().all(|p| p.chars().count() <= CHUNK));
        assert!(split("short").len() == 1);
        assert!(split("   ").is_empty());
    }

    #[test]
    fn vectors_round_trip() {
        let v = normalise(vec![3.0, 4.0]);
        assert_eq!(from_blob(&to_blob(&v)), vec![0.6, 0.8]);
    }
}
