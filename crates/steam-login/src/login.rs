//! Steam Cookie login algorithm (open source) -- stateless; storage and logging are injected via traits.
//! Flow: RSA public key -> encrypted password -> BeginAuth -> (2FA) -> PollAuth -> FinalizeLogin -> SetToken -> merge cookie.
//! Everything is based on Steam public Web APIs; the code is auditable (no malicious behavior).

use prost::Message;
use serde_json::Value;
use std::sync::Arc;

use crate::proto::*;
use crate::{decrypt_sda, generate_steam_code, AccountStore, Logger};
use base64::Engine;

const STEAM_API_URL: &str = "https://api.steampowered.com";

/// Login outcome (returned to callers; contains no sensitive token values, only lengths for diagnostics).
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub steamid: String,
    pub access_token_len: usize,
    pub refresh_token_len: usize,
    pub cookie_updated: bool,
}

/// A transfer entry returned by FinalizeLogin.
#[derive(Debug, Clone)]
pub struct TransferInfo {
    pub url: String,
    pub nonce: String,
    pub auth: String,
}

#[derive(Debug, Clone)]
pub struct FinalizeLoginResult {
    pub transfer_info: Vec<TransferInfo>,
}

#[derive(Debug)]
pub enum LoginError {
    /// Account missing or required fields absent.
    Credential(String),
    /// SDA decryption failed.
    Sda(String),
    /// Steam API call failed.
    Api(String),
    /// Storage layer write-back failed.
    Store(String),
    /// Manual intervention required (e.g. email verification code).
    NeedManual(String),
}

impl std::fmt::Display for LoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoginError::Credential(m) => write!(f, "credential error: {}", m),
            LoginError::Sda(m) => write!(f, "SDA error: {}", m),
            LoginError::Api(m) => write!(f, "API error: {}", m),
            LoginError::Store(m) => write!(f, "storage error: {}", m),
            LoginError::NeedManual(m) => write!(f, "manual action required: {}", m),
        }
    }
}
impl std::error::Error for LoginError {}

/// Stateless login service. Storage and logging are injected via traits, so the public
/// and private repos reuse one single copy of the algorithm.
pub struct SteamLogin<S: AccountStore, L: Logger> {
    store: Arc<S>,
    logger: Arc<L>,
    /// SDA decryption salt, supplied by the caller (local client / private deployment).
    /// Never hardcoded in this crate; it must match the salt used to encrypt the SDA data.
    sda_salt: String,
    client: reqwest::Client,
}

impl<S: AccountStore, L: Logger> SteamLogin<S, L> {
    /// Build the HTTP client.
    ///
    /// - `proxy = Some(url)`: force all requests through that proxy (http/https/socks5).
    /// - `proxy = None`: follow the OS proxy settings (enabled via reqwest `system-proxy`)
    ///   and the standard `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` env vars. Callers that must
    ///   ignore those (e.g. the local Steamtop client) should pass `no_proxy = true` instead.
    /// - `no_proxy = true`: ignore every system/env proxy and connect directly. Used when the
    ///   user explicitly disables proxying in the local client.
    fn build_client_with_options(proxy: Option<&str>, no_proxy: bool) -> Result<reqwest::Client, String> {
        let mut builder = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .danger_accept_invalid_certs(true)
            .cookie_store(true)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36");
        if no_proxy {
            builder = builder.no_proxy();
        } else if let Some(url) = proxy {
            let url = url.trim();
            if !url.is_empty() {
                let p = reqwest::Proxy::all(url)
                    .map_err(|e| format!("invalid proxy '{}': {}", url, e))?;
                builder = builder.proxy(p);
            }
        }
        builder.build().map_err(|e| format!("failed to build HTTP client: {}", e))
    }

    /// Constructor with full proxy control: explicit proxy, system/env fallback, or forced direct.
    pub fn new_with_options(
        store: Arc<S>,
        logger: Arc<L>,
        sda_salt: impl Into<String>,
        proxy: Option<&str>,
        no_proxy: bool,
    ) -> Result<Self, String> {
        let client = Self::build_client_with_options(proxy, no_proxy)?;
        Ok(Self { store, logger, sda_salt: sda_salt.into(), client })
    }

    /// Constructor with an explicit proxy (None = follow system/env proxy).
    pub fn new_with_proxy(
        store: Arc<S>,
        logger: Arc<L>,
        sda_salt: impl Into<String>,
        proxy: Option<&str>,
    ) -> Result<Self, String> {
        Self::new_with_options(store, logger, sda_salt, proxy, false)
    }

    /// Backward-compatible constructor: no forced proxy (system/env proxy applies).
    /// Panics only if the client cannot be built at all (same as before).
    pub fn new(store: Arc<S>, logger: Arc<L>, sda_salt: impl Into<String>) -> Self {
        Self::new_with_proxy(store, logger, sda_salt, None)
            .expect("failed to build HTTP client")
    }

    fn log(&self, msg: &str) {
        self.logger.log(msg);
    }

    /// Full login flow. Takes an account name, loads credentials from the store,
    /// and writes back the refreshed cookie on success.
    pub async fn login(&self, suser: &str) -> Result<LoginOutcome, LoginError> {
        self.log(&format!("=== Steam Cookie login: {} ===", suser));

        // 1. Load credentials (injected storage layer).
        let cred = self.store
            .load(suser)
            .await
            .map_err(LoginError::Credential)?;
        if cred.password.is_empty() {
            return Err(LoginError::Credential("account missing password".into()));
        }
        if cred.sda.is_empty() {
            return Err(LoginError::Credential("account missing SDA".into()));
        }

        // 2. Decrypt SDA -> shared_secret (salt is caller-supplied, never hardcoded here).
        let sda = decrypt_sda(&cred.sda, suser, &self.sda_salt).map_err(LoginError::Sda)?;
        let shared_secret = sda
            .get("shared_secret")
            .and_then(|v| v.as_str())
            .ok_or_else(|| LoginError::Sda("SDA missing shared_secret".into()))?
            .to_string();

        // 3. Server time (for 2FA).
        let server_time = self.fetch_steam_server_time().await;

        // 4. RSA public key -> encrypted password.
        let rsa = self.fetch_rsa_params(suser).await?;
        let encrypted_pwd = Self::encrypt_password(&cred.password, &rsa)?;

        // 5. BeginAuth.
        let session = self
            .begin_auth_session(suser, &encrypted_pwd, rsa.timestamp)
            .await?;

        // 6. 2FA (DeviceCode).
        if let Some(guard) = session.allowed_confirmations.first() {
            match guard.confirmation_type {
                x if x == EAuthSessionGuardType::DeviceCode as i32 => {
                    let code = generate_steam_code(&shared_secret, server_time)
                        .map_err(LoginError::Sda)?;
                    self.update_auth_session(
                        session.client_id,
                        session.steamid,
                        &code,
                        EAuthSessionGuardType::DeviceCode,
                    ).await?;
                    self.log("2FA code submitted successfully");
                }
                x if x == EAuthSessionGuardType::EmailCode as i32 => {
                    return Err(LoginError::NeedManual("email verification code required".into()));
                }
                _ => self.log("unknown guard type, skipping"),
            }
        }

        // 7. PollAuth -> token.
        let poll = self.poll_auth_status(session.client_id, &session.request_id, 30).await?;
        if poll.access_token.is_empty() || poll.refresh_token.is_empty() {
            return Err(LoginError::Api("polling result missing token".into()));
        }

        // 8. FinalizeLogin (fallback to access_token on failure).
        let session_id = Self::new_session_id();
        let new_cookie = match self.finalize_login(&poll.refresh_token, &session_id).await {
            Ok(result) => {
                for t in &result.transfer_info {
                    let _ = self.set_token(&t.url, &t.nonce, &t.auth, session.steamid).await;
                }
                let sls = format!("{}%7C%7C{}", session.steamid, poll.access_token);
                Self::merge_cookie(&cred.old_cookie, &sls)
            }
            Err(e) => {
                self.log(&format!("FinalizeLogin failed, using fallback: {}", e));
                let sls = format!("{}%7C%7C{}", session.steamid, poll.access_token);
                Self::merge_cookie(&cred.old_cookie, &sls)
            }
        };

        // 9. Write back the cookie (injected storage layer).
        self.store
            .save_cookie(&cred.row_id, &new_cookie, &session.steamid.to_string(), "steam_cookie_login")
            .await
            .map_err(LoginError::Store)?;

        Ok(LoginOutcome {
            steamid: session.steamid.to_string(),
            access_token_len: poll.access_token.len(),
            refresh_token_len: poll.refresh_token.len(),
            cookie_updated: true,
        })
    }

    // ---------- pure algorithm / protocol helpers ----------

    fn encode_protobuf<M: Message>(message: &M) -> String {
        base64::engine::general_purpose::STANDARD.encode(message.encode_to_vec())
    }

    fn encrypt_password(
        password: &str,
        rsa: &CAuthenticationGetPasswordRsaPublicKeyResponse,
    ) -> Result<String, LoginError> {
        use num_traits::Num;
        use rsa::{BigUint, Pkcs1v15Encrypt, RsaPublicKey};
        let n = BigUint::from_str_radix(&rsa.publickey_mod, 16)
            .map_err(|e| LoginError::Api(format!("failed to parse modulus: {}", e)))?;
        let e = BigUint::from_str_radix(&rsa.publickey_exp, 16)
            .map_err(|e| LoginError::Api(format!("failed to parse exponent: {}", e)))?;
        let key = RsaPublicKey::new(n, e).map_err(|e| LoginError::Api(format!("failed to build public key: {}", e)))?;
        let mut rng = rand::thread_rng();
        let enc = key
            .encrypt(&mut rng, Pkcs1v15Encrypt, password.as_bytes())
            .map_err(|e| LoginError::Api(format!("encryption failed: {}", e)))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(&enc))
    }

    async fn fetch_rsa_params(&self, username: &str) -> Result<CAuthenticationGetPasswordRsaPublicKeyResponse, LoginError> {
        let data = Self::encode_protobuf(&CAuthenticationGetPasswordRsaPublicKeyRequest {
            account_name: username.to_string(),
        });
        let url = format!("{}/IAuthenticationService/GetPasswordRSAPublicKey/v1/", STEAM_API_URL);
        let resp = self.client.get(&url).query(&[("input_protobuf_encoded", &data)]).send().await
            .map_err(|e| LoginError::Api(format!("RSA request failed: {}", e)))?;
        let eresult = resp.headers().get("x-eresult").and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        if eresult != 1 {
            return Err(LoginError::Api(format!("failed to get RSA public key: EResult={}", eresult)));
        }
        let body = resp.bytes().await.map_err(|e| LoginError::Api(format!("failed to read response: {}", e)))?;
        CAuthenticationGetPasswordRsaPublicKeyResponse::decode(&body[..])
            .map_err(|e| LoginError::Api(format!("failed to decode response: {}", e)))
    }

    async fn begin_auth_session(
        &self,
        username: &str,
        encrypted_password: &str,
        rsa_timestamp: u64,
    ) -> Result<CAuthenticationBeginAuthSessionViaCredentialsResponse, LoginError> {
        let message = CAuthenticationBeginAuthSessionViaCredentialsRequest {
            device_friendly_name: format!("{} (openscan)", gethostname::gethostname().into_string().unwrap_or_else(|_| "Unknown".into())),
            account_name: username.to_string(),
            encrypted_password: encrypted_password.to_string(),
            encryption_timestamp: rsa_timestamp,
            remember_login: true,
            platform_type: EAuthTokenPlatformType::MobileApp as i32,
            persistence: ESessionPersistence::Persistent as i32,
            website_id: "Community".to_string(),
            qos_level: 2,
        };
        let data = Self::encode_protobuf(&message);
        let url = format!("{}/IAuthenticationService/BeginAuthSessionViaCredentials/v1/", STEAM_API_URL);
        let resp = self.client.post(&url)
            .multipart(reqwest::multipart::Form::new().text("input_protobuf_encoded", data))
            .send().await.map_err(|e| LoginError::Api(format!("BeginAuth request failed: {}", e)))?;
        let eresult = resp.headers().get("x-eresult").and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        let body = resp.bytes().await.map_err(|e| LoginError::Api(format!("failed to read response: {}", e)))?;
        if eresult != 1 {
            return Err(LoginError::Api(format!("BeginAuth failed: EResult={}", eresult)));
        }
        CAuthenticationBeginAuthSessionViaCredentialsResponse::decode(&body[..])
            .map_err(|e| LoginError::Api(format!("failed to decode response: {}", e)))
    }

    async fn update_auth_session(
        &self,
        client_id: u64,
        steamid: u64,
        code: &str,
        code_type: EAuthSessionGuardType,
    ) -> Result<(), LoginError> {
        let message = CAuthenticationUpdateAuthSessionWithSteamGuardCodeRequest {
            client_id,
            steamid,
            code: code.to_string(),
            code_type: code_type as i32,
        };
        let data = Self::encode_protobuf(&message);
        let url = format!("{}/IAuthenticationService/UpdateAuthSessionWithSteamGuardCode/v1/", STEAM_API_URL);
        let resp = self.client.post(&url)
            .multipart(reqwest::multipart::Form::new().text("input_protobuf_encoded", data))
            .send().await.map_err(|e| LoginError::Api(format!("request failed: {}", e)))?;
        let eresult = resp.headers().get("x-eresult")
            .and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        if eresult != 1 && eresult != 29 {
            return Err(LoginError::Api(format!("UpdateAuth failed: EResult={}", eresult)));
        }
        Ok(())
    }

    async fn poll_auth_status(
        &self,
        client_id: u64,
        request_id: &[u8],
        max_polls: usize,
    ) -> Result<CAuthenticationPollAuthSessionStatusResponse, LoginError> {
        let url = format!("{}/IAuthenticationService/PollAuthSessionStatus/v1/", STEAM_API_URL);
        for _ in 0..max_polls {
            let message = CAuthenticationPollAuthSessionStatusRequest {
                client_id,
                request_id: request_id.to_vec(),
            };
            let data = Self::encode_protobuf(&message);
            let resp = self.client.post(&url)
                .multipart(reqwest::multipart::Form::new().text("input_protobuf_encoded", data))
                .send().await
                .map_err(|e| LoginError::Api(format!("request failed: {}", e)))?;
            let body = resp.bytes().await
                .map_err(|e| LoginError::Api(format!("failed to read response: {}", e)))?;
            let result = CAuthenticationPollAuthSessionStatusResponse::decode(&body[..])
                .map_err(|e| LoginError::Api(format!("decode failed: {}", e)))?;
            if !result.refresh_token.is_empty() || !result.access_token.is_empty() {
                return Ok(result);
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        Err(LoginError::Api("polling timed out".into()))
    }

    async fn finalize_login(&self, refresh_token: &str, session_id: &str) -> Result<FinalizeLoginResult, LoginError> {
        let url = "https://login.steampowered.com/jwt/finalizelogin";
        let params = [
            ("nonce", refresh_token),
            ("sessionid", session_id),
            ("redir", "https://steamcommunity.com/login/home/?goto="),
        ];
        let resp = self.client.post(url).form(&params).send().await
            .map_err(|e| LoginError::Api(format!("FinalizeLogin request failed: {}", e)))?;
        let body = resp.text().await.map_err(|e| LoginError::Api(format!("failed to read response: {}", e)))?;
        let json: Value = serde_json::from_str(&body)
            .map_err(|e| LoginError::Api(format!("failed to parse JSON: {}", e)))?;
        let mut transfer_info = Vec::new();
        if let Some(transfers) = json.get("transfer_info").and_then(|v| v.as_array()) {
            for item in transfers {
                if let (Some(url), Some(params)) = (item.get("url").and_then(|v| v.as_str()), item.get("params")) {
                    if let (Some(nonce), Some(auth)) = (
                        params.get("nonce").and_then(|v| v.as_str()),
                        params.get("auth").and_then(|v| v.as_str()),
                    ) {
                        transfer_info.push(TransferInfo { url: url.to_string(), nonce: nonce.to_string(), auth: auth.to_string() });
                    }
                }
            }
        }
        Ok(FinalizeLoginResult { transfer_info })
    }

    async fn set_token(&self, url: &str, nonce: &str, auth: &str, steamid: u64) -> Result<(), LoginError> {
        let params = [
            ("steamID", steamid.to_string()),
            ("auth", auth.to_string()),
            ("nonce", nonce.to_string()),
        ];
        self.client.post(url).form(&params).send().await
            .map_err(|e| LoginError::Api(format!("SetToken failed: {}", e)))?;
        Ok(())
    }

    async fn fetch_steam_server_time(&self) -> Option<u64> {
        let url = "https://api.steampowered.com/ITwoFactorService/QueryTime/v1/";
        let resp = self.client.post(url)
            .form(&[("steamid", "")])
            .timeout(std::time::Duration::from_secs(10))
            .send().await.ok()?;
        let body = resp.bytes().await.ok()?;
        let json: Value = serde_json::from_slice(&body).ok()?;
        json.get("response")?.get("server_time")?.as_u64()
    }

    fn new_session_id() -> String {
        use rand::Rng;
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut rng = rand::thread_rng();
        (0..24).map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char).collect()
    }

    /// Merge old cookie and replace steam_login_secure.
    fn merge_cookie(old_cookie: &str, new_steam_login_secure: &str) -> String {
        let mut cookies: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for part in old_cookie.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                cookies.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        cookies.remove("steam_login_secure");
        cookies.insert("steamLoginSecure".to_string(), new_steam_login_secure.to_string());
        cookies.into_iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AccountCredential;

    // Dummy store satisfying the bounds so we can call associated functions in tests.
    struct DummyStore;
    #[async_trait::async_trait]
    impl AccountStore for DummyStore {
        async fn load(&self, _: &str) -> Result<AccountCredential, String> { unimplemented!() }
        async fn save_cookie(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> { unimplemented!() }
    }

    #[test]
    fn merge_cookie_replaces_login_secure() {
        let old = "a=1; steam_login_secure=OLD; b=2";
        let new = SteamLogin::<DummyStore, crate::NoopLogger>::merge_cookie(old, "NEW");
        assert!(new.contains("steamLoginSecure=NEW"));
        assert!(!new.contains("OLD"));
        assert!(new.contains("a=1"));
    }

    #[test]
    fn build_client_with_valid_proxy() {
        // A well-formed proxy URL must build successfully.
        assert!(SteamLogin::<DummyStore, crate::NoopLogger>::build_client_with_options(Some("http://127.0.0.1:7890"), false).is_ok());
    }

    #[test]
    fn build_client_with_invalid_proxy() {
        // A malformed proxy URL must be reported, not silently ignored.
        assert!(SteamLogin::<DummyStore, crate::NoopLogger>::build_client_with_options(Some("not a url"), false).is_err());
    }

    #[test]
    fn build_client_without_proxy() {
        // None / empty means follow system or direct connection.
        assert!(SteamLogin::<DummyStore, crate::NoopLogger>::build_client_with_options(None, false).is_ok());
        assert!(SteamLogin::<DummyStore, crate::NoopLogger>::build_client_with_options(Some("  "), false).is_ok());
    }

    #[test]
    fn build_client_with_proxy_disabled() {
        // Explicit "off" must be accepted even when a system/env proxy is present.
        assert!(SteamLogin::<DummyStore, crate::NoopLogger>::build_client_with_options(None, true).is_ok());
    }
}
