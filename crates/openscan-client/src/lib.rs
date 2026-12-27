//! openscan-client: open-source collection client. Login for Cookie / grab tasks / scan prices / upload / execute orders (M9).
//! Publicly auditable -- users must be able to verify there is no malicious order placement.
//!
//! This crate now also provides the runnable local client: an embedded Web UI backed by
//! a local SQLite account store, wired to the shared open-source `steam-login` algorithm.

pub mod buff_login;
pub mod bufforder;
pub mod buffscan;
pub mod center;
pub mod dict;
pub mod inventory;
pub mod market;
pub mod scansteam;
pub mod modules;
pub mod price;
pub mod proxy;
pub mod salt;
pub mod session;
pub mod store;
pub mod strategy;
pub mod trade;
pub mod update;
pub mod web;

use protocol::{Decision, ScanItem};

/// Client capability contract (skeleton; parts implemented in the local client modules).
pub struct Client;

impl Client {
    /// Log in and obtain a Cookie (done locally; the Cookie is never uploaded to the center).
    pub fn login(&self, _account: &str) -> Result<String, ClientError> {
        // TODO: delegate to steam-login (see web::login_account for the wired path)
        Err(ClientError::NotImplemented)
    }

    /// Collect item market data locally (monetary unit: fen, see svcbase::Fen),
    /// then upload to the center. Prices may also be served back from the center.
    pub fn scan(&self) -> Result<Vec<ScanItem>, ClientError> {
        // TODO: local Steam orderbook scan -> upload to center
        Ok(vec![])
    }

    /// Execute a strategy decision (order placement side, publicly auditable).
    pub fn execute(&self, _d: &Decision) -> Result<(), ClientError> {
        // TODO: receive decision -> call Steam/BUFF to place order -> write back order state
        Err(ClientError::NotImplemented)
    }
}

#[derive(Debug)]
pub enum ClientError {
    NotImplemented,
    CookieExpired,
    Network(String),
}
