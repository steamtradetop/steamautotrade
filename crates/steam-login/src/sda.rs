//! SDA decryption: extract shared_secret / Session and other fields from base64 SDA data.
//! Algorithm comes from the public steamauto implementation (AES-256-ECB, key derived from
//! account name + salt).
//!
//! IMPORTANT: the salt is NEVER stored in this open-source crate. It is caller-supplied
//! (see `decrypt_sda(sda, steamuser, salt)`). SDA is ciphertext produced elsewhere, so the
//! salt must match the one used at encryption time. The local client manages the salt and
//! keeps it on the user's machine only.

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyInit};
use aes::Aes256;
use base64::Engine;
use serde_json::Value;

type Aes256EcbDec = ecb::Decryptor<Aes256>;

/// Public, non-secret padding used only when the caller passes an empty salt.
/// Its sole purpose is to keep `build_aes_key` from looping forever; it is not a credential
/// and MUST NOT be mistaken for a real SDA salt. An empty salt will not decrypt real SDA.
const EMPTY_SALT_PADDING: &str = "openscan-empty-salt-pad";

/// Derive the AES key from account name + salt: pad with salt up to 32 bytes, then truncate.
/// Mirrors the upstream implementation exactly, so a correct salt reproduces the same key.
fn build_aes_key(steamuser: &str, salt: &str) -> [u8; 32] {
    let padding = if salt.is_empty() { EMPTY_SALT_PADDING } else { salt };
    let mut key = steamuser.to_string();
    while key.len() < 32 {
        key.push_str(padding);
    }
    let mut result = [0u8; 32];
    result.copy_from_slice(&key.as_bytes()[..32]);
    result
}

/// Decrypt SDA with a caller-supplied salt. The salt is managed by the caller (local client
/// or private deployment) and is never hardcoded here.
pub fn decrypt_sda(sda_base64: &str, steamuser: &str, salt: &str) -> Result<Value, String> {
    let key = build_aes_key(steamuser, salt);

    let encrypted = base64::engine::general_purpose::STANDARD
        .decode(sda_base64)
        .map_err(|e| format!("base64 decode failed: {}", e))?;

    let cipher = Aes256EcbDec::new(&key.into());
    let mut buf = encrypted.to_vec();
    let decrypted = cipher
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|e| format!("AES decrypt failed: {}", e))?;

    let json_str = String::from_utf8(decrypted.to_vec())
        .map_err(|e| format!("UTF-8 conversion failed: {}", e))?;

    serde_json::from_str(&json_str).map_err(|e| format!("JSON parse failed: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_length_is_32() {
        assert_eq!(build_aes_key("abc", "salt").len(), 32);
    }

    #[test]
    fn empty_salt_does_not_hang() {
        // Old code did push_str("") forever. Empty salt now uses a public padding constant.
        assert_eq!(build_aes_key("abc", "").len(), 32);
    }

    #[test]
    fn salt_changes_key() {
        // Different salts must produce different keys (so a wrong salt cannot decrypt).
        let a = build_aes_key("abc", "salt-a");
        let b = build_aes_key("abc", "salt-b");
        assert_ne!(a, b);
    }

    #[test]
    fn empty_salt_padding_is_not_a_secret() {
        // Guard against accidentally reintroducing a private salt as the empty fallback.
        assert!(!EMPTY_SALT_PADDING.contains("steam78"));
    }
}
