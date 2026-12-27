//! Content-addressed file store. Originals go in once, by hash, and are never modified.
//!
//! Layout: `<root>/objects/<first 2 hex>/<remaining 62 hex>`, written via `<root>/tmp/` and an
//! atomic rename. Stored files are made read-only.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::hash::FileHash;

#[derive(Debug, Clone)]
pub struct ContentStore {
    root: PathBuf,
}

/// Result of putting a file into the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Put {
    pub hash: FileHash,
    pub size: u64,
    /// `false` when identical bytes were already stored (a duplicate).
    pub new: bool,
}

impl ContentStore {
    /// Open (creating directories if needed) a store rooted at `root`.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("objects"))?;
        fs::create_dir_all(root.join("tmp"))?;
        Ok(Self { root })
    }

    pub fn path_of(&self, hash: &FileHash) -> PathBuf {
        let hex = hash.to_hex();
        self.root.join("objects").join(&hex[..2]).join(&hex[2..])
    }

    pub fn contains(&self, hash: &FileHash) -> bool {
        self.path_of(hash).is_file()
    }

    pub fn put_file(&self, path: &Path) -> io::Result<Put> {
        self.put_reader(BufReader::new(File::open(path)?))
    }

    pub fn put_bytes(&self, bytes: &[u8]) -> io::Result<Put> {
        self.put_reader(bytes)
    }

    /// Copy `reader` into the store, hashing as it streams.
    pub fn put_reader(&self, mut reader: impl Read) -> io::Result<Put> {
        let tmp_path = self.temp_path()?;
        let result = (|| {
            let mut tmp = File::create_new(&tmp_path)?;
            let mut hasher = Sha256::new();
            let mut size = 0u64;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                tmp.write_all(&buf[..n])?;
                size += n as u64;
            }
            tmp.sync_all()?;
            let hash = FileHash::from_digest(hasher.finalize().into());
            let dest = self.path_of(&hash);
            if dest.is_file() {
                return Ok(Put {
                    hash,
                    size,
                    new: false,
                });
            }
            fs::create_dir_all(dest.parent().expect("object path has a parent"))?;
            let mut perms = tmp.metadata()?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(&tmp_path, perms)?;
            fs::rename(&tmp_path, &dest)?;
            Ok(Put {
                hash,
                size,
                new: true,
            })
        })();
        // Best effort: the temp file is gone after a successful rename.
        let _ = fs::remove_file(&tmp_path);
        result
    }

    fn temp_path(&self) -> io::Result<PathBuf> {
        let mut r = [0u8; 16];
        getrandom::fill(&mut r).map_err(|e| io::Error::other(e.to_string()))?;
        let name: String = r.iter().map(|b| format!("{b:02x}")).collect();
        Ok(self.root.join("tmp").join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_once_and_is_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let store = ContentStore::open(dir.path()).unwrap();

        let a = store.put_bytes(b"statement").unwrap();
        assert!(a.new);
        assert_eq!(a.size, 9);
        assert_eq!(a.hash, FileHash::of_bytes(b"statement"));

        let b = store.put_bytes(b"statement").unwrap();
        assert!(!b.new);
        assert_eq!(a.hash, b.hash);

        let path = store.path_of(&a.hash);
        assert_eq!(fs::read(&path).unwrap(), b"statement");
        assert!(fs::metadata(&path).unwrap().permissions().readonly());
        assert_eq!(fs::read_dir(dir.path().join("tmp")).unwrap().count(), 0);
    }
}
