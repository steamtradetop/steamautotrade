//! SDA decryption: extract shared_secret / Session and other fields from base64 SDA data.
//! Algorithm comes from the public steamauto implementation (AES-256-ECB, key derived from account name + salt).
//! The salt is a fixed platform-wide constant shipped with the client -- users never need to configure it.
//! It can still be overridden via the SDA_SALT env var for advanced/self-hosted setups.

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyInit};
use aes::Aes256;
use base64::Engine;
use serde_json::Value;

type Aes256EcbDec = ecb::Decryptor<Aes256>;

/// Fixed salt used by the platform to encrypt SDA data. Shipped with the client so end users
/// never have to set an environment variable. Matches the pro_steam deployment value.
pub const DEFAULT_SDA_SALT: &str = "steam78.com";

/// Derive the AES key from the account name: pad with salt to 32 bytes if shorter, truncate to 32 bytes.
/// The salt is never empty in practice (defaults to `DEFAULT_SDA_SALT`), so the loop always terminates.
fn build_aes_key(steamuser: &str, salt: &str) -> [u8; 32] {
    let salt = if salt.is_empty() { DEFAULT_SDA_SALT } else { salt };
    let mut key = steamuser.to_string();
    while key.len() < 32 {
        key.push_str(salt);
    }
    let mut result = [0u8; 32];
    result.copy_from_slice(&key.as_bytes()[..32]);
    result
}

/// Resolve the salt: env var `SDA_SALT` if set (and non-empty), otherwise the built-in default.
pub fn resolve_salt() -> String {
    match std::env::var("SDA_SALT") {
        Ok(s) if !s.is_empty() => s,
        _ => DEFAULT_SDA_SALT.to_string(),
    }
}

/// Decrypt SDA. Uses the built-in salt by default; override with env var SDA_SALT if needed.
pub fn decrypt_sda(sda_base64: &str, steamuser: &str) -> Result<Value, String> {
    let salt = resolve_salt();
    let key = build_aes_key(steamuser, &salt);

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
        let k = build_aes_key("abc", "salt");
        assert_eq!(k.len(), 32);
    }

    #[test]
    fn empty_salt_falls_back_to_default_no_hang() {
        // Would hang forever with the old implementation (push_str("") never grows the key).
        let k = build_aes_key("abc", "");
        assert_eq!(k.len(), 32);
        assert_eq!(resolve_salt(), DEFAULT_SDA_SALT);
    }
}
