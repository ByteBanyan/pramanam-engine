//! Passwords for locked documents.
//!
//! A password is saved for a named institution when the user ticks "Remember this password for
//! <institution>". A locked file is opened automatically only when its institution is recognised
//! (from its names, the archive path it came from, or the folder it was dropped from) and a
//! password is saved for that institution. Otherwise the user is asked. Saved passwords are never
//! tried across institutions ([`Secrets`] as a [`PasswordPolicy`]).
//!
//! Saved passwords are secrets: callers keep them in the OS keychain, never in the vault.
//! Provenance records which institution's password worked (or that it was typed), never the
//! password.

use serde::{Deserialize, Serialize};

/// A password the user chose to remember for one institution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPassword {
    /// The user's own label, e.g. `Aranya Bank` or `HDFC`.
    pub institution: String,
    pub password: String,
}

/// Everything the unlock step may use. Serialized as one keychain secret.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secrets {
    #[serde(default)]
    pub saved: Vec<SavedPassword>,
}

/// How a password was obtained. Stored in provenance; the password itself never is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordSource {
    /// Saved for this institution.
    Saved(String),
    Typed,
}

impl PasswordSource {
    pub fn label(&self) -> String {
        match self {
            PasswordSource::Saved(inst) => format!("remembered:{inst}"),
            PasswordSource::Typed => "typed".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub password: String,
    pub source: PasswordSource,
}

/// Decides which passwords may be tried on a locked file, given hints about where it came from
/// (its names, archive paths, source folders).
pub trait PasswordPolicy {
    fn candidates_for(&self, hints: &[String]) -> Vec<Candidate>;
}

/// The default: only the password saved for the recognised institution.
impl PasswordPolicy for Secrets {
    fn candidates_for(&self, hints: &[String]) -> Vec<Candidate> {
        self.guess_institution(hints)
            .and_then(|inst| self.saved_for(&inst))
            .into_iter()
            .collect()
    }
}

/// Exactly these candidates, on every file. For one explicit attempt (a typed password, or the
/// institution the user picked) and for tests.
impl PasswordPolicy for Vec<Candidate> {
    fn candidates_for(&self, _hints: &[String]) -> Vec<Candidate> {
        self.clone()
    }
}

/// Lowercase letters and digits only, so `Aranya-Bank_2024` contains `aranya bank`.
fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl Secrets {
    /// Institutions with a saved password, in the order they were saved.
    pub fn institutions(&self) -> Vec<String> {
        self.saved.iter().map(|s| s.institution.clone()).collect()
    }

    /// Save (or replace) the password for `institution`. Labels match case-insensitively.
    pub fn save_for(&mut self, institution: &str, password: &str) {
        self.forget(institution);
        self.saved.push(SavedPassword {
            institution: institution.trim().to_owned(),
            password: password.to_owned(),
        });
    }

    pub fn forget(&mut self, institution: &str) {
        let key = compact(institution);
        self.saved.retain(|s| compact(&s.institution) != key);
    }

    pub fn saved_for(&self, institution: &str) -> Option<Candidate> {
        let key = compact(institution);
        self.saved
            .iter()
            .find(|s| compact(&s.institution) == key)
            .map(|s| Candidate {
                password: s.password.clone(),
                source: PasswordSource::Saved(s.institution.clone()),
            })
    }

    /// The saved institution whose label appears in the hints (longest label wins), if any.
    pub fn guess_institution(&self, hints: &[String]) -> Option<String> {
        let hints: Vec<String> = hints.iter().map(|h| compact(h)).collect();
        self.saved
            .iter()
            .map(|s| (compact(&s.institution), &s.institution))
            .filter(|(key, _)| key.len() >= 2 && hints.iter().any(|h| h.contains(key.as_str())))
            .max_by_key(|(key, _)| key.len())
            .map(|(_, label)| label.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn institution_passwords_are_never_tried_blindly() {
        let mut s = Secrets::default();
        s.save_for("Aranya Bank", "pw-aranya");
        s.save_for("Kosh", "pw-kosh");
        s.save_for("aranya  bank", "pw-aranya-2"); // replaces, case-insensitive
        assert_eq!(s.institutions(), vec!["Kosh", "aranya  bank"]);

        let hints = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let c = s.candidates_for(&hints(&["Aranya-Bank_Apr2024.pdf"]));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].password, "pw-aranya-2");
        assert_eq!(c[0].source.label(), "remembered:aranya  bank");
        assert_eq!(
            s.guess_institution(&hints(&["statements.zip", "kosh/2024/may.pdf"]))
                .as_deref(),
            Some("Kosh")
        );
        assert!(s.candidates_for(&hints(&["statement.pdf"])).is_empty());

        s.forget("KOSH");
        assert_eq!(s.institutions(), vec!["aranya  bank"]);
    }

    #[test]
    fn old_keychain_items_still_load() {
        // Items written before recipes were removed carry extra fields; they are ignored.
        let old = r#"{"saved":[{"institution":"Aranya","password":"x"}],
                      "profile":{"name":"A"},"recipes":[],"remembered":["y"]}"#;
        let s: Secrets = serde_json::from_str(old).unwrap();
        assert_eq!(s.institutions(), vec!["Aranya"]);
    }
}
