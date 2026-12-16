//! Steam Guard 2FA code generation (standard public TOTP algorithm).
//! Steam codes are HMAC-SHA1 based TOTP: a 30-second step over the shared_secret,
//! mapped onto Steam's custom 26-character alphabet. Fully open source and auditable.

use base64::Engine;
use hmac::{Hmac, Mac};
use sha1::Sha1;

/// Steam's custom code alphabet ("23456789BCDFGHJKMNPQRTVWXY").
const STEAM_CHARS: [u8; 26] = [
    50, 51, 52, 53, 54, 55, 56, 57, 66, 67, 68, 70, 71, 72, 74, 75, 77, 78, 80, 81, 82, 84,
    86, 87, 88, 89,
];

/// Generate the current Steam Guard code from a base64 `shared_secret`.
/// `server_time` is optional; when `None`, the local clock is used (works as long as the
/// machine clock is reasonably synced, which is the normal case for a desktop client).
/// This is the same algorithm used during login, shared as one implementation.
pub fn generate_steam_code(shared_secret: &str, server_time: Option<u64>) -> Result<String, String> {
    let timestamp = server_time.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    });

    let secret = base64::engine::general_purpose::STANDARD
        .decode(shared_secret)
        .map_err(|e| format!("base64 decode failed: {}", e))?;
    let time_bytes = (timestamp / 30).to_be_bytes();

    let mut mac = Hmac::<Sha1>::new_from_slice(&secret)
        .map_err(|e| format!("failed to create HMAC: {}", e))?;
    mac.update(&time_bytes);
    let hashed = mac.finalize().into_bytes();

    let b = (hashed[19] & 0xF) as usize;
    let mut cp: i32 = (((hashed[b] & 0x7F) as i32) << 24)
        | ((hashed[b + 1] as i32) << 16)
        | ((hashed[b + 2] as i32) << 8)
        | (hashed[b + 3] as i32);

    let mut code = [0u8; 5];
    for item in &mut code {
        *item = STEAM_CHARS[cp as usize % STEAM_CHARS.len()];
        cp /= STEAM_CHARS.len() as i32;
    }
    String::from_utf8(code.to_vec()).map_err(|e| format!("code encoding failed: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_five_steam_chars() {
        // A valid base64 shared_secret; value correctness depends on time, but shape is fixed.
        let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let code = generate_steam_code(secret, Some(1_600_000_000)).unwrap();
        assert_eq!(code.len(), 5);
        assert!(code.bytes().all(|c| STEAM_CHARS.contains(&c)));
    }

    #[test]
    fn code_changes_across_steps() {
        let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let a = generate_steam_code(secret, Some(1_600_000_000)).unwrap();
        let b = generate_steam_code(secret, Some(1_600_000_030)).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn code_is_stable_within_step() {
        let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        // 1_600_000_000 and 1_600_000_010 are in the same 30s window
        // (window boundary is ...990 .. ...020 for this timestamp).
        let a = generate_steam_code(secret, Some(1_600_000_000)).unwrap();
        let b = generate_steam_code(secret, Some(1_600_000_010)).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn invalid_base64_is_rejected() {
        assert!(generate_steam_code("not!base64", Some(0)).is_err());
    }
}
