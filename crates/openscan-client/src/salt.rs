//! Local SDA salt management (open source, auditable).
//!
//! The salt is the USER'S PRIVATE value. It is never hardcoded in this repo and never uploaded.
//! Resolution order:
//!   1. Explicitly saved local config (`sda_salt`) -- the user set it in the UI.
//!   2. A deterministic default derived from the first account name + a fixed PUBLIC seed.
//!      Deterministic on purpose: after a reinstall / machine change, as long as the same first
//!      account exists, the same salt is reproduced, so locally encrypted SDA stays readable.
//!
//! NOTE ON COMPATIBILITY: SDA is ciphertext produced elsewhere. To decrypt SDA exported from
//! another system (e.g. an existing deployment), the salt MUST be set to the value that system
//! used to encrypt it -- the derived default will not match. The UI tells the user this.

use sha2::{Digest, Sha256};

use crate::store::LocalAccountStore;

/// Config key under which the user's salt is stored in the local SQLite.
pub const SALT_CONFIG_KEY: &str = "sda_salt";

/// Fixed, PUBLIC seed used only for the deterministic default. Not a secret, not a credential.
const PUBLIC_SEED: &str = "openscan-local-sda-v1";

/// Where the effective salt came from (shown in the UI, never leaks the value itself).
#[derive(Debug, Clone, PartialEq)]
pub enum SaltSource {
    /// User explicitly set and saved it.
    Custom,
    /// Derived from the first account + public seed (no user value saved yet).
    Derived,
}

/// Derive a stable default salt from the first account name.
/// SHA-256 over "<seed>|<account>" -> lowercase hex (64 chars).
pub fn derive_default_salt(first_suser: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PUBLIC_SEED.as_bytes());
    hasher.update(b"|");
    hasher.update(first_suser.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Resolve the effective salt for decryption (no side effects on read).
/// Returns the saved value if present, otherwise a derived default from the first account.
/// `resolve_and_pin` is used at login time to persist the derived default once and for all.
pub fn resolve_salt(store: &LocalAccountStore) -> Result<(String, SaltSource), String> {
    if let Some(saved) = store.get_config(SALT_CONFIG_KEY)? {
        // An explicitly saved string (including an empty one) is the user's choice.
        return Ok((saved, SaltSource::Custom));
    }

    let first = store.first_suser()?.unwrap_or_default();
    Ok((derive_default_salt(&first), SaltSource::Derived))
}

/// Resolve the salt and pin a derived default into local storage so later account changes
/// do not shift it. Called at login time only (never on a mere UI read).
pub fn resolve_and_pin(store: &LocalAccountStore) -> Result<(String, SaltSource), String> {
    let (salt, source) = resolve_salt(store)?;
    if source == SaltSource::Derived {
        store.set_config(SALT_CONFIG_KEY, &salt)?;
    }
    Ok((salt, source))
}

/// Let the user set (or clear) the salt explicitly; stored locally only.
/// Passing an empty string removes the saved value so the default is derived again.
pub fn set_custom_salt(store: &LocalAccountStore, salt: &str) -> Result<(), String> {
    if salt.is_empty() {
        // Remove the row entirely rather than storing "", so the UI shows "derived".
        store.remove_config(SALT_CONFIG_KEY)
    } else {
        store.set_config(SALT_CONFIG_KEY, salt)
    }
}

/// A safe view of the salt for the UI: source and length only, never the value.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SaltView {
    pub source: String,
    pub len: usize,
    pub configured: bool,
}

pub fn salt_view(store: &LocalAccountStore) -> Result<SaltView, String> {
    let (salt, source) = resolve_salt(store)?;
    Ok(SaltView {
        source: match source {
            SaltSource::Custom => "custom".to_string(),
            SaltSource::Derived => "derived".to_string(),
        },
        len: salt.len(),
        configured: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_salt_is_stable() {
        // Same account -> same salt across reinstall / machine change.
        assert_eq!(derive_default_salt("alice"), derive_default_salt("alice"));
    }

    #[test]
    fn derived_salt_depends_on_account() {
        assert_ne!(derive_default_salt("alice"), derive_default_salt("bob"));
    }

    #[test]
    fn derived_salt_is_64_hex() {
        let s = derive_default_salt("alice");
        assert_eq!(s.len(), 64);
        assert!(s.chars().all(|c| c.is_ascii_hexdigit()));
    }

    fn tmp_store(name: &str) -> LocalAccountStore {
        let path = std::env::temp_dir()
            .join(format!("openscan_salt_test_{}_{}.db", std::process::id(), name));
        let _ = std::fs::remove_file(&path);
        LocalAccountStore::open(path).unwrap()
    }

    #[test]
    fn view_has_no_side_effect_then_login_pins() {
        let store = tmp_store("view_no_pin");
        store.add("alice", "p", "s", "").unwrap();
        // Viewing does not persist anything.
        let (a, src_a) = resolve_salt(&store).unwrap();
        assert_eq!(src_a, SaltSource::Derived);
        assert!(store.get_config(SALT_CONFIG_KEY).unwrap().is_none());
        // Login pins the derived value; subsequent resolves reuse it.
        let (pinned, _) = resolve_and_pin(&store).unwrap();
        let (b, src_b) = resolve_salt(&store).unwrap();
        assert_eq!(pinned, b);
        assert_eq!(src_b, SaltSource::Custom);
        assert_eq!(a, b);
    }

    #[test]
    fn custom_salt_overrides_derived() {
        let store = tmp_store("custom_override");
        store.add("alice", "p", "s", "").unwrap();
        set_custom_salt(&store, "my-private-salt").unwrap();
        let (salt, src) = resolve_salt(&store).unwrap();
        assert_eq!(salt, "my-private-salt");
        assert_eq!(src, SaltSource::Custom);
    }

    #[test]
    fn clearing_salt_returns_to_derived() {
        let store = tmp_store("clear_derived");
        store.add("alice", "p", "s", "").unwrap();
        set_custom_salt(&store, "my-private-salt").unwrap();
        set_custom_salt(&store, "").unwrap();
        let (salt, src) = resolve_salt(&store).unwrap();
        assert_eq!(salt, derive_default_salt("alice"));
        assert_eq!(src, SaltSource::Derived);
    }
}
