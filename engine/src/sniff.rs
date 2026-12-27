//! What kind of file is this? Decided from the bytes, never the file name.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Pdf,
    Zip,
    Other,
}

impl FileKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileKind::Pdf => "pdf",
            FileKind::Zip => "zip",
            FileKind::Other => "other",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "pdf" => FileKind::Pdf,
            "zip" => FileKind::Zip,
            _ => FileKind::Other,
        }
    }

    pub fn of_bytes(head: &[u8]) -> Self {
        // PDF readers accept the header anywhere in the first 1024 bytes.
        let window = &head[..head.len().min(1024)];
        if window.windows(5).any(|w| w == b"%PDF-") {
            FileKind::Pdf
        } else if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
            FileKind::Zip
        } else {
            FileKind::Other
        }
    }

    pub fn of_file(path: &Path) -> io::Result<Self> {
        let mut head = Vec::with_capacity(1024);
        File::open(path)?.take(1024).read_to_end(&mut head)?;
        Ok(Self::of_bytes(&head))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs() {
        assert_eq!(FileKind::of_bytes(b"%PDF-1.7\n..."), FileKind::Pdf);
        assert_eq!(FileKind::of_bytes(b"\xef\xbb\xbf%PDF-1.4"), FileKind::Pdf);
        assert_eq!(FileKind::of_bytes(b"PK\x03\x04rest"), FileKind::Zip);
        assert_eq!(FileKind::of_bytes(b"date,amount\n"), FileKind::Other);
    }
}
