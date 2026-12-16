//! SDA decryption: extract shared_secret / Session and other fields from base64 SDA data.
//! Algorithm comes from the public steamauto implementation (AES-256-ECB, key derived from account name + salt).
//! The salt is injected via the SDA_SALT env var (the secret part; never hardcoded in source).

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyInit};
use aes::Aes256;
use base64::Engine;
use serde_json::Value;

type Aes256EcbDec = ecb::Decryptor<Aes256>;

/// Derive the AES key from the account name: pad with salt to 32 bytes if shorter, truncate to 32 bytes.
fn build_aes_key(steamuser: &str, salt: &str) -> [u8; 32] {
    let mut key = steamuser.to_string();
    while key.len() < 32 {
        key.push_str(salt);
    }
    let mut result = [0u8; 32];
    result.copy_from_slice(&key.as_bytes()[..32]);
    result
}

/// Decrypt SDA. Salt is read from env var SDA_SALT (empty string if unset).
pub fn decrypt_sda(sda_base64: &str, steamuser: &str) -> Result<Value, String> {
    let salt = std::env::var("SDA_SALT").unwrap_or_default();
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
}
