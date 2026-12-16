//! Steam Authentication Protobuf message definitions.
//!
//! Based on the protobuf definitions from steamauto.

use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationGetPasswordRsaPublicKeyRequest {
    #[prost(string, tag = "1")]
    pub account_name: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationGetPasswordRsaPublicKeyResponse {
    #[prost(string, tag = "1")]
    pub publickey_mod: String,
    #[prost(string, tag = "2")]
    pub publickey_exp: String,
    #[prost(uint64, tag = "3")]
    pub timestamp: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EAuthTokenPlatformType {
    Unknown = 0,
    SteamClient = 1,
    WebBrowser = 2,
    MobileApp = 3,
}

impl Default for EAuthTokenPlatformType {
    fn default() -> Self {
        Self::Unknown
    }
}

impl From<i32> for EAuthTokenPlatformType {
    fn from(value: i32) -> Self {
        match value {
            0 => Self::Unknown,
            1 => Self::SteamClient,
            2 => Self::WebBrowser,
            3 => Self::MobileApp,
            _ => Self::Unknown,
        }
    }
}

impl From<EAuthTokenPlatformType> for i32 {
    fn from(value: EAuthTokenPlatformType) -> Self {
        value as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EAuthSessionGuardType {
    Unknown = 0,
    None = 1,
    EmailCode = 2,
    DeviceCode = 3,
    DeviceConfirmation = 4,
    EmailConfirmation = 5,
    MachineToken = 6,
}

impl Default for EAuthSessionGuardType {
    fn default() -> Self {
        Self::Unknown
    }
}

impl From<i32> for EAuthSessionGuardType {
    fn from(value: i32) -> Self {
        match value {
            0 => Self::Unknown,
            1 => Self::None,
            2 => Self::EmailCode,
            3 => Self::DeviceCode,
            4 => Self::DeviceConfirmation,
            5 => Self::EmailConfirmation,
            6 => Self::MachineToken,
            _ => Self::Unknown,
        }
    }
}

impl From<EAuthSessionGuardType> for i32 {
    fn from(value: EAuthSessionGuardType) -> Self {
        value as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ESessionPersistence {
    Invalid = 0,
    Ephemeral = 1,
    Persistent = 2,
}

impl Default for ESessionPersistence {
    fn default() -> Self {
        Self::Invalid
    }
}

impl From<i32> for ESessionPersistence {
    fn from(value: i32) -> Self {
        match value {
            0 => Self::Invalid,
            1 => Self::Ephemeral,
            2 => Self::Persistent,
            _ => Self::Invalid,
        }
    }
}

impl From<ESessionPersistence> for i32 {
    fn from(value: ESessionPersistence) -> Self {
        value as i32
    }
}

// Field order strictly follows the protobuf definition:
// 1. device_friendly_name
// 2. account_name
// 3. encrypted_password
// 4. encryption_timestamp (uint64)
// 5. remember_login
// 6. platform_type
// 7. persistence
// 8. website_id
// 9. device_details (optional, not used)
// 10. guard_data (optional, not used)
// 11. language (optional, not used)
// 12. qos_level
#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationBeginAuthSessionViaCredentialsRequest {
    #[prost(string, tag = "1")]
    pub device_friendly_name: String,
    #[prost(string, tag = "2")]
    pub account_name: String,
    #[prost(string, tag = "3")]
    pub encrypted_password: String,
    #[prost(uint64, tag = "4")]
    pub encryption_timestamp: u64,
    #[prost(bool, tag = "5")]
    pub remember_login: bool,
    #[prost(enumeration = "EAuthTokenPlatformType", tag = "6")]
    pub platform_type: i32,
    #[prost(enumeration = "ESessionPersistence", tag = "7")]
    pub persistence: i32,
    #[prost(string, tag = "8")]
    pub website_id: String,
    #[prost(int32, tag = "12")]
    pub qos_level: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationAllowedConfirmation {
    #[prost(enumeration = "EAuthSessionGuardType", tag = "1")]
    pub confirmation_type: i32,
    #[prost(string, tag = "2")]
    pub associated_message: String,
}

// Field order strictly follows the protobuf definition:
// 1. client_id (uint64)
// 2. request_id (bytes)
// 3. interval (float!)
// 4. allowed_confirmations (repeated)
// 5. steamid (uint64)
// 6. weak_token (string)
#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationBeginAuthSessionViaCredentialsResponse {
    #[prost(uint64, tag = "1")]
    pub client_id: u64,
    #[prost(bytes = "vec", tag = "2")]
    pub request_id: Vec<u8>,
    #[prost(float, tag = "3")]
    pub interval: f32,
    #[prost(message, repeated, tag = "4")]
    pub allowed_confirmations: Vec<CAuthenticationAllowedConfirmation>,
    #[prost(uint64, tag = "5")]
    pub steamid: u64,
    #[prost(string, tag = "6")]
    pub weak_token: String,
}

// Field order strictly follows the protobuf definition:
// 1. client_id (uint64)
// 2. steamid (fixed64!)
// 3. code (string)
// 4. code_type (enum)
#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationUpdateAuthSessionWithSteamGuardCodeRequest {
    #[prost(uint64, tag = "1")]
    pub client_id: u64,
    #[prost(fixed64, tag = "2")]
    pub steamid: u64,
    #[prost(string, tag = "3")]
    pub code: String,
    #[prost(enumeration = "EAuthSessionGuardType", tag = "4")]
    pub code_type: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationUpdateAuthSessionWithSteamGuardCodeResponse {
    #[prost(float, tag = "1")]
    pub interval: f32,
}

#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationPollAuthSessionStatusRequest {
    #[prost(uint64, tag = "1")]
    pub client_id: u64,
    #[prost(bytes = "vec", tag = "2")]
    pub request_id: Vec<u8>,
}

// Field order strictly follows the protobuf definition:
// 1. new_client_id (uint64)
// 2. new_challenge_url (string)
// 3. refresh_token (string)
// 4. access_token (string)
// 5. had_remote_interaction (bool)
// 6. account_name (string)
#[derive(Clone, PartialEq, Message)]
pub struct CAuthenticationPollAuthSessionStatusResponse {
    #[prost(uint64, tag = "1")]
    pub new_client_id: u64,
    #[prost(string, tag = "2")]
    pub new_challenge_url: String,
    #[prost(string, tag = "3")]
    pub refresh_token: String,
    #[prost(string, tag = "4")]
    pub access_token: String,
    #[prost(bool, tag = "5")]
    pub had_remote_interaction: bool,
    #[prost(string, tag = "6")]
    pub account_name: String,
}
