//! SDA 解密：从 base64 SDA 数据中解出 shared_secret / Session 等字段。
//! 算法源自 steamauto 的公开实现（AES-256-ECB，key 由账号名 + salt 推导）。
//! salt 由环境变量 SDA_SALT 注入（保密点，不写死在代码里）。

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyInit};
use aes::Aes256;
use base64::Engine;
use serde_json::Value;

type Aes256EcbDec = ecb::Decryptor<Aes256>;

/// 由账号名推导 AES key：账号名不足 32 字节就用 salt 补齐，截断到 32 字节。
fn build_aes_key(steamuser: &str, salt: &str) -> [u8; 32] {
    let mut key = steamuser.to_string();
    while key.len() < 32 {
        key.push_str(salt);
    }
    let mut result = [0u8; 32];
    result.copy_from_slice(&key.as_bytes()[..32]);
    result
}

/// 解密 SDA。salt 取自环境变量 SDA_SALT（未设置则用空串）。
pub fn decrypt_sda(sda_base64: &str, steamuser: &str) -> Result<Value, String> {
    let salt = std::env::var("SDA_SALT").unwrap_or_default();
    let key = build_aes_key(steamuser, &salt);

    let encrypted = base64::engine::general_purpose::STANDARD
        .decode(sda_base64)
        .map_err(|e| format!("Base64解码失败: {}", e))?;

    let cipher = Aes256EcbDec::new(&key.into());
    let mut buf = encrypted.to_vec();
    let decrypted = cipher
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|e| format!("AES解密失败: {}", e))?;

    let json_str = String::from_utf8(decrypted.to_vec())
        .map_err(|e| format!("UTF-8转换失败: {}", e))?;

    serde_json::from_str(&json_str).map_err(|e| format!("JSON解析失败: {}", e))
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
