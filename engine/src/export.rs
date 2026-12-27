//! Export a period for someone else (a CA): one folder, laid out as the pack's `export.yaml`
//! says, with a copy of each document under its name, an index of what was read and the pack's
//! figures with every value they used. Files are copied; originals are never touched.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::library::DocRecord;
use crate::pack::{OTHER_CATEGORY, Pack};
use crate::vault::{Vault, VaultError};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReport {
    /// The folder made.
    pub folder: PathBuf,
    pub documents: usize,
}

/// The year key used across the app ("IN:2024-04-01").
pub fn year_key(d: &DocRecord) -> Option<String> {
    d.tax_year()
        .map(|t| format!("{}:{}", t.jurisdiction().as_str(), t.bounds().0))
}

/// Characters a file or folder name may not hold on any common system.
fn safe(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_owned()
}

fn csv(fields: &[&str]) -> String {
    fields
        .iter()
        .map(|f| {
            if f.contains([',', '"', '\n']) {
                format!("\"{}\"", f.replace('"', "\"\""))
            } else {
                (*f).to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(",")
        + "\n"
}

impl Vault {
    /// The pack that gives this period, if any.
    fn pack_for_year(&self, key: &str) -> Option<&Pack> {
        let j = key.split(':').next()?;
        let j = crate::taxyear::Jurisdiction::from_id(j)?;
        let id = self.packs().calendar_pack(j)?;
        self.packs().all().iter().find(|p| p.manifest.id == id)
    }

    /// Copy every document of the period `key` into a new folder inside `dest`. With
    /// `original_names`, files keep the names they arrived with.
    pub fn export_year(
        &self,
        key: &str,
        dest: &Path,
        original_names: bool,
    ) -> Result<ExportReport, VaultError> {
        let pack = self
            .pack_for_year(key)
            .ok_or_else(|| VaultError::Invalid(format!("no pack gives the period {key}")))?;
        let docs: Vec<DocRecord> = self
            .documents()?
            .into_iter()
            .filter(|d| year_key(d).as_deref() == Some(key))
            .collect();
        let Some(year) = docs.first().and_then(|d| d.tax_year()) else {
            return Err(VaultError::Invalid(format!("no documents in {key}")));
        };
        let label = self.packs().year_label(&year);
        let def = pack.export.clone().unwrap_or(crate::pack::ExportDef {
            folder: "Pramanam · {period}".into(),
            path: "{category.n} {category}/{document}".into(),
            index: true,
            figures: true,
        });
        let folder_name = safe(
            &def.folder
                .replace("{period}", &label)
                .replace("{pack}", &pack.manifest.name),
        );
        // Never write into an existing folder: add a number instead.
        let mut folder = dest.join(&folder_name);
        let mut n = 2;
        while folder.exists() {
            folder = dest.join(format!("{folder_name} ({n})"));
            n += 1;
        }
        std::fs::create_dir_all(&folder).map_err(VaultError::Io)?;

        let mut index = csv(&[
            "file", "category", "type", "issuer", "account", "from", "to", "issued", "values",
        ]);
        let mut used: BTreeSet<PathBuf> = BTreeSet::new();
        for d in &docs {
            let category_id = self
                .packs()
                .type_def(d.what())
                .map(|t| t.category.as_str())
                .unwrap_or(OTHER_CATEGORY);
            let (n, category) = pack
                .categories
                .iter()
                .enumerate()
                .find(|(_, c)| c.id == category_id)
                .map(|(i, c)| (i + 1, c.label.clone()))
                .unwrap_or((pack.categories.len(), "Other".into()));
            let original = self
                .file(&d.hash)?
                .and_then(|f| f.names.first().cloned())
                .unwrap_or_else(|| format!("{}.pdf", &d.hash.to_hex()[..12]));
            let name = if original_names {
                original
            } else {
                self.document_file_name(&d.hash)?
            };
            let rel = def
                .path
                .replace("{category.n}", &format!("{n:02}"))
                .replace("{category}", &safe(&category))
                .replace("{document}", &safe(&name));
            let mut target = folder.join(&rel);
            let (stem, ext) = match name.rsplit_once('.') {
                Some((s, e)) => (safe(s), format!(".{e}")),
                None => (safe(&name), String::new()),
            };
            let mut k = 2;
            while used.contains(&target) {
                target = target.with_file_name(format!("{stem} ({k}){ext}"));
                k += 1;
            }
            used.insert(target.clone());
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(VaultError::Io)?;
            }
            std::fs::copy(self.store().path_of(&d.hash), &target).map_err(VaultError::Io)?;
            let values = self
                .facts(&d.hash)?
                .into_iter()
                .filter_map(|f| f.value.map(|v| format!("{}={v}", f.label)))
                .collect::<Vec<_>>()
                .join("; ");
            let shown = target
                .strip_prefix(&folder)
                .unwrap_or(&target)
                .display()
                .to_string();
            index.push_str(&csv(&[
                &shown,
                &category,
                d.doc_type.label(),
                d.institution.as_deref().unwrap_or(""),
                &d.account_last4
                    .as_ref()
                    .map(|l| format!("••{l}"))
                    .unwrap_or_default(),
                &d.period.map(|p| p.0.to_string()).unwrap_or_default(),
                &d.period.map(|p| p.1.to_string()).unwrap_or_default(),
                &d.issued.map(|i| i.to_string()).unwrap_or_default(),
                &values,
            ]));
        }
        let write = |name: &str, text: &str| {
            std::fs::write(folder.join(name), text).map_err(VaultError::Io)
        };
        if def.index {
            write("index.csv", &index)?;
        }
        if def.figures {
            let mut out = csv(&[
                "figure", "type", "total", "currency", "date", "value", "from", "page",
            ]);
            for f in self.figures()?.into_iter().filter(|f| f.year_key == key) {
                let ty = crate::model::DocumentType::from_id(&f.doc_type).label();
                let total = f.total.to_string();
                let cur = f.currency.clone().unwrap_or_default();
                out.push_str(&csv(&[&f.title, ty, &total, &cur, "", "", "total", ""]));
                for i in &f.items {
                    let mut from = i.label.clone();
                    let _ = write!(from, " ({})", &i.hash[..12]);
                    out.push_str(&csv(&[
                        &f.title,
                        ty,
                        "",
                        &cur,
                        &i.date.map(|d| d.to_string()).unwrap_or_default(),
                        &i.value.to_string(),
                        &from,
                        &i.page.to_string(),
                    ]));
                }
            }
            write("figures.csv", &out)?;
        }
        log::info!(
            "export: {} document(s) of {key} to a new folder",
            docs.len()
        );
        Ok(ExportReport {
            folder,
            documents: docs.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_and_csv_is_quoted() {
        assert_eq!(safe("FY 2024/25: a?"), "FY 2024-25- a-");
        assert_eq!(csv(&["a,b", "c\"d", "e"]), "\"a,b\",\"c\"\"d\",e\n");
    }
}
