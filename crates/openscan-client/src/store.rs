//! Local SQLite account store (open source, auditable).
//! Backs the local client: accounts live only on the user's machine, cookies never leave it.
//! Implements the `AccountStore` trait from `steam-login`, so the same login algorithm is reused.

use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::Local;
use rusqlite::{params, Connection, OptionalExtension};
use steam_login::{AccountCredential, AccountStore};

/// Local account store backed by SQLite.
pub struct LocalAccountStore {
    conn: Mutex<Connection>,
}

/// Safe view of an account for the Web UI. No secrets are echoed back in plaintext.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AccountView {
    pub id: i64,
    pub suser: String,
    pub steamid: String,
    pub has_pwd: bool,
    pub has_sda: bool,
    pub cookie_len: usize,
    pub updated_at: String,
}

fn now_str() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

impl LocalAccountStore {
    /// Open (or create) the local database and ensure the schema exists.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let conn = Connection::open(&path)
            .map_err(|e| format!("failed to open db {}: {}", path.display(), e))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS steam_user_trade (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                suser      TEXT NOT NULL UNIQUE,
                steamid    TEXT NOT NULL DEFAULT '',
                pwd        TEXT NOT NULL DEFAULT '',
                sda        TEXT NOT NULL DEFAULT '',
                cookie     TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS app_config (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
             );",
        )
        .map_err(|e| format!("failed to init schema: {}", e))?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Read a local config value (e.g. the user's private SDA salt).
    pub fn get_config(&self, key: &str) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT value FROM app_config WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("failed to read config '{}': {}", key, e))
    }

    /// Write a local config value. Never uploaded; stays in this SQLite file.
    pub fn set_config(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "INSERT INTO app_config (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(|e| format!("failed to save config '{}': {}", key, e))?;
        Ok(())
    }

    /// Remove a local config value (used to clear the custom salt).
    pub fn remove_config(&self, key: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute("DELETE FROM app_config WHERE key = ?1", params![key])
            .map_err(|e| format!("failed to remove config '{}': {}", key, e))?;
        Ok(())
    }

    /// The first (lowest id) account name. Used as a stable base for deriving the default salt,
    /// so a reinstall / machine change with the same account reproduces the same salt.
    pub fn first_suser(&self) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT suser FROM steam_user_trade ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("failed to read first account: {}", e))
    }

    /// List all accounts in a safe view (secrets redacted).
    pub fn list(&self) -> Result<Vec<AccountView>, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare("SELECT id, suser, steamid, pwd, sda, cookie, updated_at FROM steam_user_trade ORDER BY id")
            .map_err(|e| format!("failed to prepare list query: {}", e))?;
        let rows = stmt
            .query_map([], |r| {
                let pwd: String = r.get(3)?;
                let sda: String = r.get(4)?;
                let cookie: String = r.get(5)?;
                Ok(AccountView {
                    id: r.get(0)?,
                    suser: r.get(1)?,
                    steamid: r.get(2)?,
                    has_pwd: !pwd.is_empty(),
                    has_sda: !sda.is_empty(),
                    cookie_len: cookie.len(),
                    updated_at: r.get(6)?,
                })
            })
            .map_err(|e| format!("failed to query accounts: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read account row: {}", e))?);
        }
        Ok(out)
    }

    /// Insert a new account. Returns the new row id.
    pub fn add(&self, suser: &str, pwd: &str, sda: &str) -> Result<i64, String> {
        if suser.trim().is_empty() {
            return Err("suser must not be empty".into());
        }
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "INSERT INTO steam_user_trade (suser, pwd, sda, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![suser.trim(), pwd, sda, now_str()],
        )
        .map_err(|e| format!("failed to add account (duplicate suser?): {}", e))?;
        Ok(conn.last_insert_rowid())
    }

    /// Update the stored SDA ciphertext for an account. Used right after insertion to
    /// back-fill the encrypted form of a plaintext JSON the user pasted in the UI.
    pub fn update_sda(&self, id: i64, sda: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "UPDATE steam_user_trade SET sda = ?1, updated_at = ?2 WHERE id = ?3",
            params![sda, now_str(), id],
        )
        .map_err(|e| format!("failed to update sda: {}", e))?;
        Ok(())
    }

    /// Delete an account by row id.
    pub fn delete(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        let changed = conn
            .execute("DELETE FROM steam_user_trade WHERE id = ?1", params![id])
            .map_err(|e| format!("failed to delete account: {}", e))?;
        if changed == 0 {
            return Err(format!("account id {} not found", id));
        }
        Ok(())
    }

    /// Resolve a row id to its account name (for id-based login).
    pub fn suser_by_id(&self, id: i64) -> Result<String, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT suser FROM steam_user_trade WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .map_err(|e| format!("account id {} not found: {}", id, e))
    }
}

#[async_trait]
impl AccountStore for LocalAccountStore {
    async fn load(&self, suser: &str) -> Result<AccountCredential, String> {
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT id, steamid, pwd, sda, cookie FROM steam_user_trade WHERE suser = ?1",
            params![suser],
            |r| {
                let id: i64 = r.get(0)?;
                Ok(AccountCredential {
                    row_id: id.to_string(),
                    steamid: r.get(1)?,
                    password: r.get(2)?,
                    sda: r.get(3)?,
                    old_cookie: r.get(4)?,
                })
            },
        )
        .map_err(|e| format!("account '{}' not found: {}", suser, e))
    }

    async fn save_cookie(
        &self,
        row_id: &str,
        new_cookie: &str,
        steamid: &str,
        reason: &str,
    ) -> Result<(), String> {
        let _ = reason; // reserved for audit trail
        let id: i64 = row_id.parse().map_err(|e| format!("invalid row id '{}': {}", row_id, e))?;
        let conn = self.conn.lock().map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "UPDATE steam_user_trade SET cookie = ?1, steamid = ?2, updated_at = ?3 WHERE id = ?4",
            params![new_cookie, steamid, now_str(), id],
        )
        .map_err(|e| format!("failed to save cookie: {}", e))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_store(name: &str) -> LocalAccountStore {
        // Use a unique temp file so tests don't share state and we exercise the real SQLite path.
        let path = std::env::temp_dir().join(format!(
            "openscan_test_{}_{}.db",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_file(&path);
        LocalAccountStore::open(path).unwrap()
    }

    #[test]
    fn add_list_delete_roundtrip() {
        let store = mem_store("add_list_delete");
        let id = store.add("tester", "pwd123", "sdaBase64").unwrap();
        let list = store.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].suser, "tester");
        assert!(list[0].has_pwd);
        assert!(list[0].has_sda);
        assert_eq!(list[0].cookie_len, 0);
        assert_eq!(store.suser_by_id(id).unwrap(), "tester");
        store.delete(id).unwrap();
        assert!(store.list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn load_and_save_cookie() {
        let store = mem_store("load_save_cookie");
        let id = store.add("loader", "p", "s").unwrap();
        let cred = store.load("loader").await.unwrap();
        assert_eq!(cred.row_id, id.to_string());
        assert_eq!(cred.password, "p");
        store
            .save_cookie(&cred.row_id, "cookie=NEW", "76561198", "test")
            .await
            .unwrap();
        let list = store.list().unwrap();
        assert!(list[0].cookie_len > 0);
        assert_eq!(list[0].steamid, "76561198");
    }
}
