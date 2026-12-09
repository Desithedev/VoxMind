//! Secret storage abstraction backed by OS credential manager (`keyring`) or in-memory map.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use crate::error::StorageError;

/// Default service name registered in Windows Credential Manager.
pub const DEFAULT_KEYRING_SERVICE: &str = "call-agent";

/// Redacts all occurrences of `secret` from diagnostic text before storing or logging.
#[must_use]
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    text.replace(secret, "[redacted]")
}

/// Abstract secret storage backend so plain-text credentials are never stored in SQLite.
pub trait SecretStore: Send + Sync {
    /// Stores or updates `secret` under the opaque reference key `secret_ref`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::SecretStore`] if `secret_ref` is empty or the underlying
    /// credential backend rejects the operation.
    fn set_secret(&self, secret_ref: &str, secret: &str) -> Result<(), StorageError>;

    /// Retrieves the secret associated with `secret_ref`, or `Ok(None)` if no entry exists.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::SecretStore`] if `secret_ref` is empty or the credential
    /// backend fails.
    fn get_secret(&self, secret_ref: &str) -> Result<Option<String>, StorageError>;

    /// Deletes any secret stored under `secret_ref` (succeeds if already absent).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::SecretStore`] if `secret_ref` is empty or deletion fails.
    fn delete_secret(&self, secret_ref: &str) -> Result<(), StorageError>;

    /// Checks whether a secret exists for `secret_ref` without returning its value.
    ///
    /// # Errors
    ///
    /// Propagates any [`StorageError::SecretStore`] from [`Self::get_secret`].
    fn has_secret(&self, secret_ref: &str) -> Result<bool, StorageError> {
        Ok(self.get_secret(secret_ref)?.is_some())
    }
}

fn validate_secret_ref(secret_ref: &str) -> Result<&str, StorageError> {
    let trimmed = secret_ref.trim();
    if trimmed.is_empty() {
        return Err(StorageError::SecretStore(
            "secret reference must not be empty".to_owned(),
        ));
    }
    Ok(trimmed)
}

/// OS credential store implementation powered by `keyring` (`windows-native`).
#[derive(Debug, Clone)]
pub struct KeyringSecretStore {
    service: String,
}

impl KeyringSecretStore {
    /// Creates a [`KeyringSecretStore`] scoped to the given OS service identifier.
    #[must_use]
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self::new(DEFAULT_KEYRING_SERVICE)
    }
}

impl SecretStore for KeyringSecretStore {
    fn set_secret(&self, secret_ref: &str, secret: &str) -> Result<(), StorageError> {
        let key = validate_secret_ref(secret_ref)?;
        let entry = keyring::Entry::new(&self.service, key)
            .map_err(|err| StorageError::SecretStore(redact_secret(&err.to_string(), secret)))?;
        entry
            .set_password(secret)
            .map_err(|err| StorageError::SecretStore(redact_secret(&err.to_string(), secret)))
    }

    fn get_secret(&self, secret_ref: &str) -> Result<Option<String>, StorageError> {
        let key = validate_secret_ref(secret_ref)?;
        let entry = keyring::Entry::new(&self.service, key)
            .map_err(|err| StorageError::SecretStore(err.to_string()))?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(StorageError::SecretStore(err.to_string())),
        }
    }

    fn delete_secret(&self, secret_ref: &str) -> Result<(), StorageError> {
        let key = validate_secret_ref(secret_ref)?;
        let entry = keyring::Entry::new(&self.service, key)
            .map_err(|err| StorageError::SecretStore(err.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(StorageError::SecretStore(err.to_string())),
        }
    }
}

/// Thread-safe in-memory [`SecretStore`] for automated tests and ephemeral sessions.
///
/// Its [`fmt::Debug`] implementation redacts all stored secret values.
#[derive(Clone, Default)]
pub struct MemorySecretStore {
    entries: Arc<RwLock<HashMap<String, String>>>,
}

impl MemorySecretStore {
    /// Creates an empty [`MemorySecretStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for MemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.entries.read().map(|guard| guard.len()).unwrap_or(0);
        f.debug_struct("MemorySecretStore")
            .field("entry_count", &count)
            .field("values", &"[redacted]")
            .finish()
    }
}

impl SecretStore for MemorySecretStore {
    fn set_secret(&self, secret_ref: &str, secret: &str) -> Result<(), StorageError> {
        let key = validate_secret_ref(secret_ref)?;
        let mut guard = self
            .entries
            .write()
            .map_err(|_| StorageError::SecretStore("secret store lock poisoned".to_owned()))?;
        guard.insert(key.to_owned(), secret.to_owned());
        Ok(())
    }

    fn get_secret(&self, secret_ref: &str) -> Result<Option<String>, StorageError> {
        let key = validate_secret_ref(secret_ref)?;
        let guard = self
            .entries
            .read()
            .map_err(|_| StorageError::SecretStore("secret store lock poisoned".to_owned()))?;
        Ok(guard.get(key).cloned())
    }

    fn delete_secret(&self, secret_ref: &str) -> Result<(), StorageError> {
        let key = validate_secret_ref(secret_ref)?;
        let mut guard = self
            .entries
            .write()
            .map_err(|_| StorageError::SecretStore("secret store lock poisoned".to_owned()))?;
        guard.remove(key);
        Ok(())
    }
}
