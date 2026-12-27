//! Unlock secrets (passwords saved per institution) in the OS keychain.
//!
//! One keychain item per person (`account`), not per vault: the same person's documents may sit
//! in several vaults. They never go into the vault folder, which the user may sync anywhere.

use crate::unlock::Secrets;

const DEFAULT_SERVICE: &str = "com.bytebanyan.pramanam-engine";
static SERVICE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Keep this program's items under another name; call before anything else here. macOS guards
/// each program's items, so one signed differently needs its own.
pub fn use_service(name: &'static str) {
    let _ = SERVICE.set(name);
}

fn service() -> &'static str {
    SERVICE.get_or_init(|| DEFAULT_SERVICE)
}
/// Default keychain account for the person using this computer.
pub const PERSONAL: &str = "unlock:personal";

#[derive(Debug, thiserror::Error)]
pub enum SecretsError {
    #[error("keychain: {0}")]
    Keychain(#[from] keyring::Error),
    #[error("keychain item is not valid Pramanam secrets: {0}")]
    Format(#[from] serde_json::Error),
}

pub struct KeychainSecrets {
    entry: keyring::Entry,
}

impl KeychainSecrets {
    pub fn new(account: &str) -> Result<Self, SecretsError> {
        Ok(Self {
            entry: keyring::Entry::new(service(), account)?,
        })
    }

    /// The account to use: `PRAMANAM_KEYCHAIN_ACCOUNT` if set (tests, several people), else [`PERSONAL`].
    pub fn default_account() -> String {
        std::env::var("PRAMANAM_KEYCHAIN_ACCOUNT").unwrap_or_else(|_| PERSONAL.to_owned())
    }

    /// Stored secrets, or empty ones if nothing is stored yet.
    pub fn load(&self) -> Result<Secrets, SecretsError> {
        match self.entry.get_password() {
            Ok(json) => Ok(serde_json::from_str(&json)?),
            Err(keyring::Error::NoEntry) => Ok(Secrets::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, secrets: &Secrets) -> Result<(), SecretsError> {
        Ok(self.entry.set_password(&serde_json::to_string(secrets)?)?)
    }

    pub fn delete(&self) -> Result<(), SecretsError> {
        match self.entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// Keychain account for the external engine's API key.
const ENDPOINT_KEY: &str = "endpoint:api-key";

/// The external engine's API key, if one is saved.
pub fn endpoint_key() -> Result<Option<String>, SecretsError> {
    match keyring::Entry::new(service(), ENDPOINT_KEY)?.get_password() {
        Ok(k) => Ok(Some(k)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Save the external engine's API key, or forget it when `key` is empty.
pub fn set_endpoint_key(key: &str) -> Result<(), SecretsError> {
    let entry = keyring::Entry::new(service(), ENDPOINT_KEY)?;
    if key.is_empty() {
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    } else {
        Ok(entry.set_password(key)?)
    }
}
