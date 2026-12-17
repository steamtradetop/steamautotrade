//! Local SQLite account store (open source, auditable).
//! Backs the local client: accounts live only on the user's machine, cookies never leave it.
//! Implements the `AccountStore` trait from `steam-login`, so the same login algorithm is reused.

use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::Local;
use rusqlite::{params, Connection, OptionalExtension};
use steam_login::{AccountCredential, AccountStore};

use crate::scansteam::SteamPriceResult;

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

/// Safe per-account inventory overview cached in SQLite.
#[derive(Debug, Clone, serde::Serialize)]
pub struct InventorySummary {
    pub account_id: i64,
    pub steamid: String,
    pub appid: i64,
    pub contextid: i64,
    pub total_items: i64,
    pub tradable_items: i64,
    /// `never` / `ok` / `error`.
    pub status: String,
    pub last_error: String,
    pub last_refresh_at: String,
}

/// Safe inventory item view. Raw Steam JSON is kept locally but never returned to the UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct InventoryItem {
    pub assetid: String,
    pub classid: String,
    pub instanceid: String,
    pub name: String,
    pub market_name: String,
    pub item_type: String,
    pub amount: i64,
    pub tradable: bool,
    pub marketable: bool,
    pub icon_url: String,
    /// BUFF lowest listing price in CNY fen (aligned with `steam_item_basic.sellprice`).
    /// 0 means no price yet; the local client does not fetch live prices on its own.
    pub sellprice_fen: i64,
    /// Kept in the local SQLite only; never serialized to the Web UI.
    #[serde(skip_serializing)]
    pub raw_json: String,
}

/// Parsed inventory snapshot written to the local database in one transaction.
#[derive(Debug, Clone)]
pub struct InventorySnapshot {
    pub steamid: String,
    pub appid: i64,
    pub contextid: i64,
    pub total_items: i64,
    pub tradable_items: i64,
    pub items: Vec<InventoryItem>,
}

fn now_str() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// One daily Steam price history row (local SQLite; USD cents).
#[derive(Debug, Clone, serde::Serialize)]
pub struct PriceHistoryRow {
    pub ddate: String,
    pub steambuy: i64,
    pub steamsell: i64,
    pub steambuy_max: i64,
    pub steambuy_min: i64,
    pub steamsell_max: i64,
    pub steamsell_min: i64,
    pub onsalenum: i64,
    pub onbuynum: i64,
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
             );
             CREATE TABLE IF NOT EXISTS inventory_summary (
                account_id      INTEGER PRIMARY KEY,
                steamid         TEXT NOT NULL DEFAULT '',
                appid           INTEGER NOT NULL DEFAULT 730,
                contextid       INTEGER NOT NULL DEFAULT 2,
                total_items     INTEGER NOT NULL DEFAULT 0,
                tradable_items  INTEGER NOT NULL DEFAULT 0,
                status          TEXT NOT NULL DEFAULT 'never',
                last_error      TEXT NOT NULL DEFAULT '',
                last_refresh_at TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS inventory_item (
                account_id INTEGER NOT NULL,
                appid      INTEGER NOT NULL,
                contextid  INTEGER NOT NULL,
                assetid    TEXT NOT NULL,
                classid    TEXT NOT NULL DEFAULT '',
                instanceid TEXT NOT NULL DEFAULT '',
                name       TEXT NOT NULL DEFAULT '',
                market_name TEXT NOT NULL DEFAULT '',
                item_type  TEXT NOT NULL DEFAULT '',
                amount     INTEGER NOT NULL DEFAULT 1,
                tradable   INTEGER NOT NULL DEFAULT 0,
                marketable INTEGER NOT NULL DEFAULT 0,
                icon_url   TEXT NOT NULL DEFAULT '',
                sellprice_fen INTEGER NOT NULL DEFAULT 0,
                raw_json   TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (account_id, appid, contextid, assetid)
             );
             CREATE INDEX IF NOT EXISTS idx_inventory_item_account
                ON inventory_item(account_id);
             CREATE TABLE IF NOT EXISTS steam_price_history (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                ddate         TEXT NOT NULL DEFAULT '',
                ts            TEXT NOT NULL DEFAULT '',
                appid         INTEGER NOT NULL DEFAULT 730,
                hashname      TEXT NOT NULL DEFAULT '',
                steambuy      INTEGER NOT NULL DEFAULT 0,
                steamsell     INTEGER NOT NULL DEFAULT 0,
                steambuy2     INTEGER NOT NULL DEFAULT 0,
                steambuy3     INTEGER NOT NULL DEFAULT 0,
                steamsell2    INTEGER NOT NULL DEFAULT 0,
                steamsell3    INTEGER NOT NULL DEFAULT 0,
                steambuynum   INTEGER NOT NULL DEFAULT 0,
                steambuynum2  INTEGER NOT NULL DEFAULT 0,
                steambuynum3  INTEGER NOT NULL DEFAULT 0,
                steamsellnum  INTEGER NOT NULL DEFAULT 0,
                steamsellnum2 INTEGER NOT NULL DEFAULT 0,
                steamsellnum3 INTEGER NOT NULL DEFAULT 0,
                onsalenum     INTEGER NOT NULL DEFAULT 0,
                onbuynum      INTEGER NOT NULL DEFAULT 0,
                steambuy_max  INTEGER NOT NULL DEFAULT 0,
                steambuy_min  INTEGER NOT NULL DEFAULT 0,
                steamsell_max INTEGER NOT NULL DEFAULT 0,
                steamsell_min INTEGER NOT NULL DEFAULT 0,
                UNIQUE(hashname, ddate)
             );"
        )
        .map_err(|e| format!("failed to init schema: {}", e))?;

        // Migrate older local DBs that predate the price column.
        let has_price_col = conn
            .prepare("PRAGMA table_info(inventory_item)")
            .map_err(|e| format!("failed to inspect inventory_item: {}", e))?
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| format!("failed to read inventory_item columns: {}", e))?
            .filter_map(Result::ok)
            .any(|c| c == "sellprice_fen");
        if !has_price_col {
            conn.execute(
                "ALTER TABLE inventory_item ADD COLUMN sellprice_fen INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|e| format!("failed to add sellprice_fen column: {}", e))?;
        }

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Read a local config value (e.g. the user's private SDA salt).
    pub fn get_config(&self, key: &str) -> Result<Option<String>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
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
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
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
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute("DELETE FROM app_config WHERE key = ?1", params![key])
            .map_err(|e| format!("failed to remove config '{}': {}", key, e))?;
        Ok(())
    }

    /// The first (lowest id) account name. Used as a stable base for deriving the default salt,
    /// so a reinstall / machine change with the same account reproduces the same salt.
    pub fn first_suser(&self) -> Result<Option<String>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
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
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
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
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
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
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "UPDATE steam_user_trade SET sda = ?1, updated_at = ?2 WHERE id = ?3",
            params![sda, now_str(), id],
        )
        .map_err(|e| format!("failed to update sda: {}", e))?;
        Ok(())
    }

    /// Delete an account by row id.
    pub fn delete(&self, id: i64) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let changed = conn
            .execute("DELETE FROM steam_user_trade WHERE id = ?1", params![id])
            .map_err(|e| format!("failed to delete account: {}", e))?;
        if changed == 0 {
            return Err(format!("account id {} not found", id));
        }
        // Foreign keys are not enabled on every SQLite build; clean cached rows explicitly.
        conn.execute(
            "DELETE FROM inventory_item WHERE account_id = ?1",
            params![id],
        )
        .map_err(|e| format!("failed to delete cached inventory items: {}", e))?;
        conn.execute(
            "DELETE FROM inventory_summary WHERE account_id = ?1",
            params![id],
        )
        .map_err(|e| format!("failed to delete cached inventory summary: {}", e))?;
        Ok(())
    }

    /// Resolve a row id to its account name (for id-based login).
    pub fn suser_by_id(&self, id: i64) -> Result<String, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT suser FROM steam_user_trade WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .map_err(|e| format!("account id {} not found: {}", id, e))
    }

    /// Load full credentials by account id. Used by inventory refresh, which needs the
    /// saved Cookie but never returns it through the Web API.
    pub fn credential_by_id(&self, id: i64) -> Result<AccountCredential, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT id, steamid, pwd, sda, cookie FROM steam_user_trade WHERE id = ?1",
            params![id],
            |r| {
                Ok(AccountCredential {
                    row_id: r.get::<_, i64>(0)?.to_string(),
                    steamid: r.get(1)?,
                    password: r.get(2)?,
                    sda: r.get(3)?,
                    old_cookie: r.get(4)?,
                })
            },
        )
        .map_err(|e| format!("account id {} not found: {}", id, e))
    }

    /// All cached inventory overviews, keyed by local account id in the UI.
    pub fn inventory_summaries(&self) -> Result<Vec<InventorySummary>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT account_id, steamid, appid, contextid, total_items, tradable_items,
                        status, last_error, last_refresh_at
                 FROM inventory_summary ORDER BY account_id",
            )
            .map_err(|e| format!("failed to prepare inventory summary query: {}", e))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(InventorySummary {
                    account_id: r.get(0)?,
                    steamid: r.get(1)?,
                    appid: r.get(2)?,
                    contextid: r.get(3)?,
                    total_items: r.get(4)?,
                    tradable_items: r.get(5)?,
                    status: r.get(6)?,
                    last_error: r.get(7)?,
                    last_refresh_at: r.get(8)?,
                })
            })
            .map_err(|e| format!("failed to query inventory summaries: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read inventory summary row: {}", e))?);
        }
        Ok(out)
    }

    /// One cached inventory overview.
    pub fn inventory_summary(&self, account_id: i64) -> Result<Option<InventorySummary>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT account_id, steamid, appid, contextid, total_items, tradable_items,
                    status, last_error, last_refresh_at
             FROM inventory_summary WHERE account_id = ?1",
            params![account_id],
            |r| {
                Ok(InventorySummary {
                    account_id: r.get(0)?,
                    steamid: r.get(1)?,
                    appid: r.get(2)?,
                    contextid: r.get(3)?,
                    total_items: r.get(4)?,
                    tradable_items: r.get(5)?,
                    status: r.get(6)?,
                    last_error: r.get(7)?,
                    last_refresh_at: r.get(8)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("failed to read inventory summary: {}", e))
    }

    /// Cached inventory items for the detail view.
    pub fn inventory_items(&self, account_id: i64) -> Result<Vec<InventoryItem>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT assetid, classid, instanceid, name, market_name, item_type,
                        amount, tradable, marketable, icon_url, sellprice_fen
                 FROM inventory_item
                WHERE account_id = ?1
                ORDER BY name, assetid",
            )
            .map_err(|e| format!("failed to prepare inventory item query: {}", e))?;
        let rows = stmt
            .query_map(params![account_id], |r| {
                let tradable: i64 = r.get(7)?;
                let marketable: i64 = r.get(8)?;
                Ok(InventoryItem {
                    assetid: r.get(0)?,
                    classid: r.get(1)?,
                    instanceid: r.get(2)?,
                    name: r.get(3)?,
                    market_name: r.get(4)?,
                    item_type: r.get(5)?,
                    amount: r.get(6)?,
                    tradable: tradable != 0,
                    marketable: marketable != 0,
                    icon_url: r.get(9)?,
                    sellprice_fen: r.get(10)?,
                    raw_json: String::new(),
                })
            })
            .map_err(|e| format!("failed to query inventory items: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read inventory item row: {}", e))?);
        }
        Ok(out)
    }

    /// Replace one account's cached inventory in a single transaction.
    pub fn save_inventory(
        &self,
        account_id: i64,
        snapshot: &InventorySnapshot,
    ) -> Result<(), String> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("failed to start inventory tx: {}", e))?;
        let refreshed_at = now_str();

        tx.execute(
            "DELETE FROM inventory_item WHERE account_id = ?1",
            params![account_id],
        )
        .map_err(|e| format!("failed to clear inventory items: {}", e))?;
        tx.execute(
            "DELETE FROM inventory_summary WHERE account_id = ?1",
            params![account_id],
        )
        .map_err(|e| format!("failed to clear inventory summary: {}", e))?;
        tx.execute(
            "INSERT INTO inventory_summary (
                account_id, steamid, appid, contextid, total_items, tradable_items,
                status, last_error, last_refresh_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'ok', '', ?7)",
            params![
                account_id,
                snapshot.steamid,
                snapshot.appid,
                snapshot.contextid,
                snapshot.total_items,
                snapshot.tradable_items,
                refreshed_at,
            ],
        )
        .map_err(|e| format!("failed to save inventory summary: {}", e))?;

        for item in &snapshot.items {
            tx.execute(
                "INSERT INTO inventory_item (
                    account_id, appid, contextid, assetid, classid, instanceid,
                    name, market_name, item_type, amount, tradable, marketable,
                    icon_url, sellprice_fen, raw_json, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    account_id,
                    snapshot.appid,
                    snapshot.contextid,
                    item.assetid,
                    item.classid,
                    item.instanceid,
                    item.name,
                    item.market_name,
                    item.item_type,
                    item.amount,
                    if item.tradable { 1 } else { 0 },
                    if item.marketable { 1 } else { 0 },
                    item.icon_url,
                    item.sellprice_fen,
                    item.raw_json,
                    refreshed_at,
                ],
            )
            .map_err(|e| format!("failed to save inventory item: {}", e))?;
        }

        tx.commit()
            .map_err(|e| format!("failed to commit inventory tx: {}", e))
    }

    /// Persist one Steam orderbook snapshot to the local daily history.
    ///
    /// One row per item per day (`UNIQUE(hashname, ddate)`); the buy/sell first-level
    /// high/low for the day are aggregated from repeated scans. Prices are USD cents.
    pub fn save_price_history(
        &self,
        appid: i64,
        hashname: &str,
        r: &SteamPriceResult,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let today = Local::now().format("%Y-%m-%d").to_string();
        let ts = now_str();

        let existing: Option<(i64, i64, i64, i64)> = conn
            .query_row(
                "SELECT steambuy_max, steambuy_min, steamsell_max, steamsell_min
                 FROM steam_price_history WHERE hashname = ?1 AND ddate = ?2",
                params![hashname, today],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("failed to read price history: {}", e))?;

        let (bmax, bmin, smax, smin) = match existing {
            Some((old_bmax, old_bmin, old_smax, old_smin)) => {
                let bmax = if r.steambuy > old_bmax { r.steambuy } else { old_bmax };
                let bmin = if r.steambuy > 0 && (old_bmin == 0 || r.steambuy < old_bmin) {
                    r.steambuy
                } else {
                    old_bmin
                };
                let smax = if r.steamsell > 0 && r.steamsell > old_smax {
                    r.steamsell
                } else {
                    old_smax
                };
                let smin = if r.steamsell > 0 && (old_smin == 0 || r.steamsell < old_smin) {
                    r.steamsell
                } else {
                    old_smin
                };
                (bmax, bmin, smax, smin)
            }
            None => (r.steambuy, r.steambuy, r.steamsell, r.steamsell),
        };

        conn.execute(
            "INSERT INTO steam_price_history (
                ddate, ts, appid, hashname,
                steambuy, steamsell, steambuy2, steambuy3, steamsell2, steamsell3,
                steambuynum, steambuynum2, steambuynum3,
                steamsellnum, steamsellnum2, steamsellnum3,
                onsalenum, onbuynum,
                steambuy_max, steambuy_min, steamsell_max, steamsell_min
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)
             ON CONFLICT(hashname, ddate) DO UPDATE SET
                ts = excluded.ts, appid = excluded.appid,
                steambuy = excluded.steambuy, steamsell = excluded.steamsell,
                steambuy2 = excluded.steambuy2, steambuy3 = excluded.steambuy3,
                steamsell2 = excluded.steamsell2, steamsell3 = excluded.steamsell3,
                steambuynum = excluded.steambuynum, steambuynum2 = excluded.steambuynum2,
                steambuynum3 = excluded.steambuynum3,
                steamsellnum = excluded.steamsellnum, steamsellnum2 = excluded.steamsellnum2,
                steamsellnum3 = excluded.steamsellnum3,
                onsalenum = excluded.onsalenum, onbuynum = excluded.onbuynum,
                steambuy_max = excluded.steambuy_max, steambuy_min = excluded.steambuy_min,
                steamsell_max = excluded.steamsell_max, steamsell_min = excluded.steamsell_min",
            params![
                today, ts, appid, hashname,
                r.steambuy, r.steamsell, r.steambuy2, r.steambuy3, r.steamsell2, r.steamsell3,
                r.steambuynum, r.steambuynum2, r.steambuynum3,
                r.steamsellnum, r.steamsellnum2, r.steamsellnum3,
                r.onsalenum, r.onbuynum, bmax, bmin, smax, smin,
            ],
        )
        .map_err(|e| format!("failed to save price history: {}", e))?;
        Ok(())
    }

    /// Recent daily history for one item, newest first.
    pub fn price_history(
        &self,
        hashname: &str,
        limit: i64,
    ) -> Result<Vec<PriceHistoryRow>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT ddate, steambuy, steamsell, steambuy_max, steambuy_min,
                        steamsell_max, steamsell_min, onsalenum, onbuynum
                 FROM steam_price_history
                 WHERE hashname = ?1
                 ORDER BY ddate DESC
                 LIMIT ?2",
            )
            .map_err(|e| format!("failed to prepare price history query: {}", e))?;
        let rows = stmt
            .query_map(params![hashname, limit], |row| {
                Ok(PriceHistoryRow {
                    ddate: row.get(0)?,
                    steambuy: row.get(1)?,
                    steamsell: row.get(2)?,
                    steambuy_max: row.get(3)?,
                    steambuy_min: row.get(4)?,
                    steamsell_max: row.get(5)?,
                    steamsell_min: row.get(6)?,
                    onsalenum: row.get(7)?,
                    onbuynum: row.get(8)?,
                })
            })
            .map_err(|e| format!("failed to query price history: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read price history row: {}", e))?);
        }
        Ok(out)
    }

    /// Mark the last inventory refresh as failed without destroying the previous counts.
    pub fn mark_inventory_error(
        &self,
        account_id: i64,
        steamid: &str,
        error: &str,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "INSERT INTO inventory_summary (
                account_id, steamid, appid, contextid, total_items, tradable_items,
                status, last_error, last_refresh_at
             ) VALUES (?1, ?2, 730, 2, 0, 0, 'error', ?3, '')
             ON CONFLICT(account_id) DO UPDATE SET
                steamid = excluded.steamid,
                status = 'error',
                last_error = excluded.last_error",
            params![account_id, steamid, error],
        )
        .map_err(|e| format!("failed to mark inventory error: {}", e))?;
        Ok(())
    }
}

#[async_trait]
impl AccountStore for LocalAccountStore {
    async fn load(&self, suser: &str) -> Result<AccountCredential, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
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
        let id: i64 = row_id
            .parse()
            .map_err(|e| format!("invalid row id '{}': {}", row_id, e))?;
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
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
        let path =
            std::env::temp_dir().join(format!("openscan_test_{}_{}.db", std::process::id(), name));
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

    #[test]
    fn inventory_snapshot_roundtrip_and_cleanup() {
        let store = mem_store("inventory_roundtrip");
        let id = store.add("inv_user", "p", "s").unwrap();
        let snapshot = InventorySnapshot {
            steamid: "76561199".into(),
            appid: 730,
            contextid: 2,
            total_items: 3,
            tradable_items: 2,
            items: vec![
                InventoryItem {
                    assetid: "1".into(),
                    classid: "10".into(),
                    instanceid: "0".into(),
                    name: "AK-47 | Test".into(),
                    market_name: "AK-47 | Test (Field-Tested)".into(),
                    item_type: "Rifle".into(),
                    amount: 2,
                    tradable: true,
                    marketable: true,
                    icon_url: "http://example.invalid/icon.jpg".into(),
                    sellprice_fen: 0,
                    raw_json: "{\"tradable\":1}".into(),
                },
                InventoryItem {
                    assetid: "2".into(),
                    classid: "11".into(),
                    instanceid: "0".into(),
                    name: "Case".into(),
                    market_name: "Case".into(),
                    item_type: "Base Grade Container".into(),
                    amount: 1,
                    tradable: false,
                    marketable: true,
                    icon_url: String::new(),
                    sellprice_fen: 0,
                    raw_json: "{}".into(),
                },
            ],
        };

        store.save_inventory(id, &snapshot).unwrap();
        let summary = store.inventory_summary(id).unwrap().unwrap();
        assert_eq!(summary.status, "ok");
        assert_eq!(summary.total_items, 3);
        assert_eq!(summary.tradable_items, 2);
        assert_eq!(store.inventory_items(id).unwrap().len(), 2);
        assert_eq!(store.inventory_summaries().unwrap().len(), 1);

        store
            .mark_inventory_error(id, "76561199", "cookie expired")
            .unwrap();
        let failed = store.inventory_summary(id).unwrap().unwrap();
        assert_eq!(failed.status, "error");
        assert_eq!(failed.last_error, "cookie expired");
        assert_eq!(failed.total_items, 3);

        store.delete(id).unwrap();
        assert!(store.inventory_summary(id).unwrap().is_none());
        assert!(store.inventory_items(id).unwrap().is_empty());
    }

    #[test]
    fn inventory_item_price_column_migrates_from_old_db() {
        let path = std::env::temp_dir().join(format!("openscan_test_{}_old.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        // Simulate an older DB whose inventory_item table predates sellprice_fen.
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE inventory_item (
                    account_id INTEGER NOT NULL, appid INTEGER NOT NULL, contextid INTEGER NOT NULL,
                    assetid TEXT NOT NULL, classid TEXT NOT NULL DEFAULT '', instanceid TEXT NOT NULL DEFAULT '',
                    name TEXT NOT NULL DEFAULT '', market_name TEXT NOT NULL DEFAULT '', item_type TEXT NOT NULL DEFAULT '',
                    amount INTEGER NOT NULL DEFAULT 1, tradable INTEGER NOT NULL DEFAULT 0, marketable INTEGER NOT NULL DEFAULT 0,
                    icon_url TEXT NOT NULL DEFAULT '', raw_json TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY(account_id, appid, contextid, assetid)
                );",
            )
            .unwrap();
        }
        let store = LocalAccountStore::open(&path).unwrap();
        assert!(store.inventory_items(1).unwrap().is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn price_history_one_row_per_day_with_day_extremes() {
        use crate::scansteam::SteamPriceResult;
        let store = mem_store("price_history");
        let hashname = "SSG 08 | Blue Spruce (Factory New)";

        let first = SteamPriceResult {
            steambuy: 66,
            steamsell: 69,
            steambuynum: 9370,
            steamsellnum: 192,
            onsalenum: 192,
            onbuynum: 9370,
            ..Default::default()
        };
        store.save_price_history(730, hashname, &first).unwrap();

        let second = SteamPriceResult {
            steambuy: 71,
            steamsell: 64,
            steambuynum: 9400,
            steamsellnum: 180,
            onsalenum: 180,
            onbuynum: 9400,
            ..Default::default()
        };
        store.save_price_history(730, hashname, &second).unwrap();

        let rows = store.price_history(hashname, 30).unwrap();
        // One row per item per day.
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        // Latest snapshot wins for the current level.
        assert_eq!(row.steambuy, 71);
        assert_eq!(row.steamsell, 64);
        // Day high/low aggregated across the two scans.
        assert_eq!(row.steambuy_max, 71);
        assert_eq!(row.steambuy_min, 66);
        assert_eq!(row.steamsell_max, 69);
        assert_eq!(row.steamsell_min, 64);
    }
}
