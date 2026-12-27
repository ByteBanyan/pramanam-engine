//! A document's name, made from what was read: "Indian Overseas Bank · Bank statement · ••1234 ·
//! Apr 2025". The stored original and its file name never change; this is the name shown and
//! used when exporting. Packs may later give their own templates.

use chrono::{Datelike, NaiveDate};

use crate::library::DocRecord;
use crate::model::DocumentType;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The name for a read document, or `None` when too little was read to name it (then the
/// original file name stays).
pub fn document_name(d: &DocRecord) -> Option<String> {
    let what = match (&d.kind, d.doc_type) {
        (Some(k), DocumentType::Other) => Some(capitalise(k)),
        (None, DocumentType::Other) => None,
        (_, t) => Some(t.label().to_owned()),
    };
    if d.institution.is_none() && what.is_none() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    parts.extend(d.institution.clone());
    parts.extend(what);
    if let Some(l4) = &d.account_last4 {
        parts.push(format!("••{l4}"));
    }
    if let Some((a, b)) = d.period {
        parts.push(span(a, b));
    } else if let Some(i) = d.issued {
        parts.push(day(i));
    }
    Some(safe(&parts.join(" · ")))
}

/// The file name to show and export: the document's name with the original's extension, or the
/// original name.
pub fn file_name(d: Option<&DocRecord>, original: &str) -> String {
    let ext = std::path::Path::new(original)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default();
    d.and_then(document_name)
        .map(|n| format!("{n}{ext}"))
        .unwrap_or_else(|| original.to_owned())
}

fn day(d: NaiveDate) -> String {
    format!("{} {} {}", d.day(), MONTHS[d.month0() as usize], d.year())
}

/// "Apr 2025" for a whole month, "Apr–Jun 2025" for whole months in one year, else the days.
fn span(a: NaiveDate, b: NaiveDate) -> String {
    let month_start = a.day() == 1;
    let month_end = b.succ_opt().is_some_and(|n| n.day() == 1);
    let m = |d: NaiveDate| MONTHS[d.month0() as usize];
    if month_start && month_end {
        if (a.year(), a.month()) == (b.year(), b.month()) {
            return format!("{} {}", m(a), a.year());
        }
        if a.year() == b.year() {
            return format!("{}–{} {}", m(a), m(b), a.year());
        }
        return format!("{} {} – {} {}", m(a), a.year(), m(b), b.year());
    }
    format!("{} – {}", day(a), day(b))
}

fn capitalise(s: &str) -> String {
    let mut c = s.trim().chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// No characters Finder or other systems reject in file names.
fn safe(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(150)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn spans_read_like_people_write_them() {
        assert_eq!(span(d(2025, 4, 1), d(2025, 4, 30)), "Apr 2025");
        assert_eq!(span(d(2025, 4, 1), d(2025, 6, 30)), "Apr–Jun 2025");
        assert_eq!(span(d(2025, 4, 1), d(2026, 3, 31)), "Apr 2025 – Mar 2026");
        assert_eq!(
            span(d(2025, 4, 3), d(2025, 5, 2)),
            "3 Apr 2025 – 2 May 2025"
        );
    }

    #[test]
    fn names_are_safe_file_names() {
        assert_eq!(safe("A/B: C"), "A-B- C");
    }
}
