//! Inbox: turn what the user dropped (files and folders) into a list of files to take in.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Every file under `paths`, depth-first in name order, skipping hidden entries (`.DS_Store`,
/// `.git`, ...). A path that is a file is taken as is, even if hidden: the user chose it.
pub fn collect_files(paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in paths {
        let meta = fs::metadata(p)?;
        if meta.is_dir() {
            walk(p, &mut out)?;
        } else if meta.is_file() {
            out.push(p.clone());
        }
    }
    Ok(out)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = e.path();
        let meta = fs::metadata(&path)?;
        if meta.is_dir() {
            walk(&path, out)?;
        } else if meta.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_folders_and_skips_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("2024/jan")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("2024/jan/b.pdf"), "b").unwrap();
        fs::write(root.join("2024/a.csv"), "a").unwrap();
        fs::write(root.join(".DS_Store"), "x").unwrap();
        fs::write(root.join(".git/config"), "x").unwrap();
        let single = root.join("2024/a.csv");

        let files = collect_files(&[root.to_owned(), single.clone()]).unwrap();
        let rel: Vec<_> = files
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().to_owned())
            .collect();
        assert_eq!(
            rel,
            vec![
                PathBuf::from("2024/a.csv"),
                PathBuf::from("2024/jan/b.pdf"),
                PathBuf::from("2024/a.csv")
            ]
        );
    }
}
