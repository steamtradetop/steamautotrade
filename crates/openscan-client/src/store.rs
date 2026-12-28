//! Local SQLite account store (open source, auditable).
//! Backs the local client: accounts live only on the user's machine, cookies never leave it.
//! Implements the `AccountStore` trait from `steam-login`, so the same login algorithm is reused.

use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{FixedOffset, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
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
    /// BUFF Cookie 长度（仅本机保存；不回显明文）。
    pub cookiebuff_len: usize,
    /// 是否绑定了 BUFF Cookie。
    pub has_buff: bool,
    /// 1=启用, 0=禁用。
    pub state: i64,
    /// 本地当前选中账号。
    pub is_active: bool,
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
    /// BUFF highest buy-order price in CNY fen; 0 = no buy order.
    pub buffbuy_fen: i64,
    /// BUFF listing / buy-order counts.
    pub buff_sell_num: i64,
    pub buff_buy_num: i64,
    /// Steam 最新卖一/买一价（美元美分），本地批量估价回填；0=暂无盘口价。
    pub steamsell: i64,
    pub steambuy: i64,
    /// Steam 买一/卖一挂单数量（对齐 pro_steam basic.steambuynum / steamsellnum）。
    pub steambuynum: i64,
    pub steamsellnum: i64,
    /// Steam 中国区最低在售价（人民币分，`priceoverview?currency=23` 精确口径）；
    /// 0 = 未取到。`steamsell` 是美元美分，折人民币有 10%+ 误差，策略优先用本字段。
    pub steamsell_cny: i64,
    /// 最近一次本地估价时间。
    pub price_at: String,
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

/// 中国时区 UTC+8 固定偏移。业务日期/时间戳一律按此时区，不跟随机器本地时区，
/// 保证本地客户端与中心"今天"的边界一致（中心 Worker 也按 UTC+8 截日期）。
fn cn_offset() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("+8h offset is valid")
}

/// 当前中国时区时间（UTC 时间换算到 UTC+8）。
fn cn_now() -> chrono::DateTime<FixedOffset> {
    Utc::now().with_timezone(&cn_offset())
}

fn now_str() -> String {
    cn_now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 今天的中国日期（YYYY-MM-DD），用于价格历史按天去重。
fn today_cn() -> String {
    cn_now().format("%Y-%m-%d").to_string()
}

/// One daily Steam price history row (local SQLite; USD cents).
///
/// 字段名对齐中心 `steam_item_history`：当天买/卖一价记最高/最低，
/// 第二/三档价格与各档数量随最新一次扫描刷新。
#[derive(Debug, Clone, serde::Serialize)]
pub struct PriceHistoryRow {
    pub ddate: String,
    pub hashname: String,
    pub steambuymax: i64,
    pub steambuymin: i64,
    pub steamsellmax: i64,
    pub steamsellmin: i64,
    pub steambuy2: i64,
    pub steambuy3: i64,
    pub steamsell2: i64,
    pub steamsell3: i64,
    pub onsalenum: i64,
    pub onbuynum: i64,
}

/// One daily BUFF history row (local SQLite; CNY fen). 字段对齐 `buff_item_history`。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BuffHistoryRow {
    pub ddate: String,
    pub hashname: String,
    pub sellprice: i64,
    pub sellpricemax: i64,
    pub sellpricemin: i64,
    pub sellnum: i64,
    pub buyprice: i64,
    pub buypricemax: i64,
    pub buypricemin: i64,
    pub buynum: i64,
}

/// 本地字典条目（marketHashName ↔ buffid / 中文名）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DictEntry {
    pub market_hash_name: String,
    pub cname: String,
    pub buffid: i64,
    pub gameid: i64,
    pub kind: String,
}

/// 本地价格快照缓存条目（对齐中心 `steam_item_basic` 现价列）。
///
/// 快照只存最新现价（打底查询用）；按天走势历史仍由本地两张 history 表维护。
/// 金额单位：Steam 美分、BUFF 人民币分；0 表示该侧暂无有效价。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BasicEntry {
    pub hashname: String,
    pub gameid: i64,
    pub cname: String,
    pub buffid: i64,
    pub kind: String,
    /// Steam 卖一（美分）→ basic.steamsellmax
    pub steamsellmax: i64,
    /// Steam 买一（美分）→ basic.steambuymax
    pub steambuymax: i64,
    /// BUFF 在售价（分）→ basic.sellprice
    pub sellprice: i64,
    /// BUFF 求购价（分）→ basic.buyprice
    pub buyprice: i64,
    pub sellnum: i64,
    pub buynum: i64,
}

/// 本地缓存的现价行（供前端展示与估价兜底查询）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BasicQuote {
    pub hashname: String,
    pub gameid: i64,
    pub cname: String,
    pub buffid: i64,
    pub kind: String,
    pub steamsellmax: i64,
    pub steambuymax: i64,
    pub sellprice: i64,
    pub buyprice: i64,
    pub sellnum: i64,
    pub buynum: i64,
}

/// 策略决策结果（本地 buysell 回写；对齐 pro_steam `steam_strategy_holding`）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StrategyRecord {
    pub hashname: String,
    pub algorithm: String,
    /// 建议卖价（人民币分）。
    pub price: i64,
    /// 决策说明摘要（层级|成本|方向|利润率）。
    pub decision: String,
    /// 层级名：L4-利润潜力 / L5-有求购 / L6-兜底 / L6-无数据。
    pub tier: String,
    pub priority: i32,
    pub nexttime: String,
    pub state: i64,
    pub runcount: i64,
    pub lastruntime: String,
    pub uptime: String,
    /// 卖 BUFF 利润率（%；L4 判定口径，同 pro_steam `s2b_profit`）。
    pub s2b: f64,
    /// 卖 Steam 利润率（%；L4 判定口径，同 pro_steam `b2s_profit`）。
    pub b2s: f64,
    /// 卖 BUFF 到手利润率（%，同 `bper`）。
    pub bper: f64,
    /// 卖 Steam 到手利润率（%，同 `sper`；方向判定依据）。
    pub sper: f64,
    /// Steam 侧建议挂单价（人民币分，买家实付）。
    pub steam_sell_fen: i64,
    /// Steam 侧到手价（人民币分，×0.87）。
    pub steam_receive_fen: i64,
    /// BUFF 侧建议挂单价（人民币分）。
    pub buff_sell_fen: i64,
    /// BUFF 侧到手价（人民币分，×0.95）。
    pub buff_receive_fen: i64,
    /// 目标平台建议挂单价 / 到手价（人民币分）。
    pub target_sell_fen: i64,
    pub target_receive_fen: i64,
    /// 兜底成本（人民币分）。
    pub cost: i64,
    /// sell_steam / sell_buff / skip。
    pub direction: String,
    /// 买入参考价（人民币分）。
    pub buy_price: i64,
    /// 建议卖价低于客户底价 → 不建议挂出。
    pub below_floor: bool,
    /// 买入参考价高于客户上限 → 不建议买。
    pub above_ceiling: bool,
}

/// 单件饰品的底价 / 上限覆盖（人民币分；0 = 继承全局默认）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PriceLimitView {
    pub hashname: String,
    pub floor_fen: i64,
    pub ceiling_fen: i64,
}

/// 本机 BUFF 在架在售单快照（人民币分）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SellOrderRecord {
    pub buff_order_id: String,
    pub account_id: i64,
    pub suser: String,
    pub assetid: String,
    pub buffid: i64,
    pub market_hash_name: String,
    pub buff_sell_price: i64,
    pub buff_income: i64,
    pub num: i64,
    pub uptime: String,
}

/// 一条 Steam 社区市场在售挂单（本机快照）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SteamListing {
    pub listingid: String,
    pub account_id: i64,
    pub suser: String,
    pub assetid: String,
    pub market_hash_name: String,
    /// 买家支付价（人民币分）。
    pub price_fen: i64,
    /// 卖家到手价（人民币分）。
    pub receive_fen: i64,
    pub updated_at: String,
}

fn read_steam_listing_row(r: &Row<'_>) -> rusqlite::Result<SteamListing> {
    Ok(SteamListing {
        listingid: r.get(0)?,
        account_id: r.get(1)?,
        suser: r.get(2)?,
        assetid: r.get(3)?,
        market_hash_name: r.get(4)?,
        price_fen: r.get(5)?,
        receive_fen: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

/// 一次 Steam 钱包余额快照（本地追加，用于看钱到没到）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SteamWallet {
    pub account_id: i64,
    pub suser: String,
    pub balance_fen: i64,
    pub pending_fen: i64,
    pub uptime: String,
}

fn read_steam_wallet_row(r: &Row<'_>) -> rusqlite::Result<SteamWallet> {
    Ok(SteamWallet {
        account_id: r.get(0)?,
        suser: r.get(1)?,
        balance_fen: r.get(2)?,
        pending_fen: r.get(3)?,
        uptime: r.get(4)?,
    })
}

/// 一条 Steam 市场成交流水（本地）。
///
/// 口径：`kind=buy` 的 `price_fen` 是买家支付价；`kind=sell` 是卖家到手价。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SteamMarketEvent {
    pub kind: String,
    pub market_hash_name: String,
    pub listingid: String,
    pub classid: String,
    pub instanceid: String,
    pub appid: i64,
    pub price_fen: i64,
    pub time_ms: i64,
    pub event_date: String,
}

fn read_market_event_row(r: &Row<'_>) -> rusqlite::Result<SteamMarketEvent> {
    Ok(SteamMarketEvent {
        kind: r.get(0)?,
        market_hash_name: r.get(1)?,
        listingid: r.get(2)?,
        classid: r.get(3)?,
        instanceid: r.get(4)?,
        appid: r.get(5)?,
        price_fen: r.get(6)?,
        time_ms: r.get(7)?,
        event_date: r.get(8)?,
    })
}

/// 成交流水的去重键：同一挂单同一方向只算一次。
/// 没有 listingid 时退回「classid_instanceid + 毫秒时间」。
pub(crate) fn market_event_key(
    kind: &str,
    listingid: &str,
    classid: &str,
    instanceid: &str,
    time_ms: i64,
) -> String {
    if !listingid.is_empty() {
        format!("{}:{}", kind, listingid)
    } else {
        format!("{}:{}_{}_{}", kind, classid, instanceid, time_ms)
    }
}

/// 毫秒时间戳 → 中国本地日期（YYYY-MM-DD）；非法值返回空串。
fn event_date_from_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    match chrono::DateTime::from_timestamp_millis(ms) {
        Some(dt) => dt
            .with_timezone(&cn_offset())
            .format("%Y-%m-%d")
            .to_string(),
        None => String::new(),
    }
}

fn read_sell_order_row(r: &Row<'_>) -> rusqlite::Result<SellOrderRecord> {
    Ok(SellOrderRecord {
        buff_order_id: r.get(0)?,
        account_id: r.get(1)?,
        suser: r.get(2)?,
        assetid: r.get(3)?,
        buffid: r.get(4)?,
        market_hash_name: r.get(5)?,
        buff_sell_price: r.get(6)?,
        buff_income: r.get(7)?,
        num: r.get(8)?,
        uptime: r.get(9)?,
    })
}

/// 本机 BUFF 在挂求购单快照（人民币分）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BuyOrderRecord {
    pub orderid: String,
    pub account_id: i64,
    pub suser: String,
    pub buffid: i64,
    pub market_hash_name: String,
    pub myval: i64,
    pub num: i64,
    pub uptime: String,
}

fn read_buy_order_row(r: &Row<'_>) -> rusqlite::Result<BuyOrderRecord> {
    Ok(BuyOrderRecord {
        orderid: r.get(0)?,
        account_id: r.get(1)?,
        suser: r.get(2)?,
        buffid: r.get(3)?,
        market_hash_name: r.get(4)?,
        myval: r.get(5)?,
        num: r.get(6)?,
        uptime: r.get(7)?,
    })
}
/// 本地价格快照状态（供前端展示缓存版本与覆盖情况）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BasicStatus {
    /// 本地缓存条目总数。
    pub count: i64,
    /// 快照版本号（manifest.version）。
    pub version: i64,
    /// 快照日期（YYYY-MM-DD）。
    pub date: String,
    /// 本地记录的快照 sha256。
    pub sha256: String,
    /// 最近一次同步时间。
    pub synced_at: String,
}

/// 本地字典状态（供前端展示字典版本与覆盖情况）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DictStatus {
    /// 本地字典条目总数。
    pub count: i64,
    /// 含 BUFF 商品 id 的条目数。
    pub buff_count: i64,
    /// 快照版本号（manifest.version）。
    pub version: i64,
    /// 快照日期（YYYY-MM-DD）。
    pub date: String,
    /// 本地记录的快照 sha256。
    pub sha256: String,
    /// 最近一次同步时间。
    pub synced_at: String,
}

impl LocalAccountStore {
    /// Open (or create) the local database and ensure the schema exists.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let conn = Connection::open(&path)
            .map_err(|e| format!("failed to open db {}: {}", path.display(), e))?;
        // DDL 单一来源：仓库 sqlfile/openscan/ 目录，与中心表结构对齐，便于后续同步。
        let schema_files = [
            include_str!("../../../sqlfile/openscan/steam_user_trade.sql"),
            include_str!("../../../sqlfile/openscan/app_config.sql"),
            include_str!("../../../sqlfile/openscan/inventory_summary.sql"),
            include_str!("../../../sqlfile/openscan/inventory_item.sql"),
            include_str!("../../../sqlfile/openscan/steam_item_history.sql"),
            include_str!("../../../sqlfile/openscan/buff_item_history.sql"),
            include_str!("../../../sqlfile/openscan/item_dict.sql"),
            include_str!("../../../sqlfile/openscan/steam_item_basic.sql"),
            include_str!("../../../sqlfile/openscan/steam_strategy_holding.sql"),
            include_str!("../../../sqlfile/openscan/strategy_price_limit.sql"),
            include_str!("../../../sqlfile/openscan/buff_order_selling.sql"),
            include_str!("../../../sqlfile/openscan/buff_order_buying.sql"),
            include_str!("../../../sqlfile/openscan/steam_listing.sql"),
            include_str!("../../../sqlfile/openscan/steam_wallet.sql"),
            include_str!("../../../sqlfile/openscan/steam_listing_gone.sql"),
            include_str!("../../../sqlfile/openscan/steam_market_event.sql"),
        ];
        for ddl in schema_files {
            conn.execute_batch(ddl)
                .map_err(|e| format!("failed to init schema: {}", e))?;
        }

        // Migrate older local DBs that predate the price columns.
        let existing_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(inventory_item)")
            .map_err(|e| format!("failed to inspect inventory_item: {}", e))?
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| format!("failed to read inventory_item columns: {}", e))?
            .filter_map(Result::ok)
            .collect();
        let price_columns = [
            ("sellprice_fen", "INTEGER NOT NULL DEFAULT 0"),
            ("buffbuy_fen", "INTEGER NOT NULL DEFAULT 0"),
            ("buff_sell_num", "INTEGER NOT NULL DEFAULT 0"),
            ("buff_buy_num", "INTEGER NOT NULL DEFAULT 0"),
            ("steamsell", "INTEGER NOT NULL DEFAULT 0"),
            ("steambuy", "INTEGER NOT NULL DEFAULT 0"),
            ("steambuynum", "INTEGER NOT NULL DEFAULT 0"),
            ("steamsellnum", "INTEGER NOT NULL DEFAULT 0"),
            ("steamsell_cny", "INTEGER NOT NULL DEFAULT 0"),
            ("price_at", "TEXT NOT NULL DEFAULT ''"),
        ];
        for (col, decl) in price_columns {
            if !existing_cols.iter().any(|c| c == col) {
                conn.execute(
                    &format!("ALTER TABLE inventory_item ADD COLUMN {} {}", col, decl),
                    [],
                )
                .map_err(|e| format!("failed to add {col} column: {e}"))?;
            }
        }

        // Migrate older account rows that predate the BUFF cookie / state / active columns.
        let account_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(steam_user_trade)")
            .map_err(|e| format!("failed to inspect steam_user_trade: {}", e))?
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| format!("failed to read steam_user_trade columns: {}", e))?
            .filter_map(Result::ok)
            .collect();
        let account_columns = [
            ("cookiebuff", "TEXT NOT NULL DEFAULT ''"),
            ("state", "INTEGER NOT NULL DEFAULT 1"),
            ("kind", "TEXT NOT NULL DEFAULT ''"),
            ("is_active", "INTEGER NOT NULL DEFAULT 0"),
        ];
        for (col, decl) in account_columns {
            if !account_cols.iter().any(|c| c == col) {
                conn.execute(
                    &format!("ALTER TABLE steam_user_trade ADD COLUMN {} {}", col, decl),
                    [],
                )
                .map_err(|e| format!("failed to add {col} column: {e}"))?;
            }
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
            .prepare(
                "SELECT id, suser, steamid, pwd, sda, cookie, cookiebuff, state, is_active, updated_at
                 FROM steam_user_trade ORDER BY id",
            )
            .map_err(|e| format!("failed to prepare list query: {}", e))?;
        let rows = stmt
            .query_map([], |r| {
                let pwd: String = r.get(3)?;
                let sda: String = r.get(4)?;
                let cookie: String = r.get(5)?;
                let cookiebuff: String = r.get(6)?;
                let state: i64 = r.get(7)?;
                let is_active: i64 = r.get(8)?;
                Ok(AccountView {
                    id: r.get(0)?,
                    suser: r.get(1)?,
                    steamid: r.get(2)?,
                    has_pwd: !pwd.is_empty(),
                    has_sda: !sda.is_empty(),
                    cookie_len: cookie.len(),
                    cookiebuff_len: cookiebuff.len(),
                    has_buff: !cookiebuff.is_empty(),
                    state,
                    is_active: is_active != 0,
                    updated_at: r.get(9)?,
                })
            })
            .map_err(|e| format!("failed to query accounts: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read account row: {}", e))?);
        }
        Ok(out)
    }

    /// 按本地账号行 id 取账号视图（含登录名、是否绑定 BUFF Cookie 等）。
    pub fn account_view(&self, id: i64) -> Result<AccountView, String> {
        self.list()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| format!("account id {} not found", id))
    }

    /// Whether an account with the same login name already exists (重复绑定校验).
    pub fn exists_suser(&self, suser: &str) -> Result<bool, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM steam_user_trade WHERE suser = ?1",
                params![suser.trim()],
                |r| r.get(0),
            )
            .map_err(|e| format!("failed to check duplicate account: {}", e))?;
        Ok(count > 0)
    }

    /// Insert a new account. Returns the new row id.
    /// `cookiebuff` 为可选 BUFF Cookie（仅本机保存，不发起 BUFF 请求）。
    pub fn add(
        &self,
        suser: &str,
        pwd: &str,
        sda: &str,
        cookiebuff: &str,
    ) -> Result<i64, String> {
        let name = suser.trim().to_string();
        if name.is_empty() {
            return Err("suser must not be empty".into());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "INSERT INTO steam_user_trade (suser, pwd, sda, cookiebuff, state, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)",
            params![name, pwd, sda, cookiebuff, now_str()],
        )
        .map_err(|e| format!("failed to add account (duplicate suser?): {}", e))?;
        let id = conn.last_insert_rowid();
        // 第一个账号默认成为当前账号；已有当前账号时不抢占。
        let active_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM steam_user_trade WHERE is_active = 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if active_count == 0 {
            conn.execute(
                "UPDATE steam_user_trade SET is_active = 1 WHERE id = ?1",
                params![id],
            )
            .map_err(|e| format!("failed to set active account: {}", e))?;
        }
        Ok(id)
    }

    /// Save / replace the BUFF Cookie for an account (local only; no BUFF request).
    pub fn update_buff_cookie(&self, id: i64, cookiebuff: &str) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let changed = conn
            .execute(
                "UPDATE steam_user_trade SET cookiebuff = ?1, updated_at = ?2 WHERE id = ?3",
                params![cookiebuff, now_str(), id],
            )
            .map_err(|e| format!("failed to save BUFF cookie: {}", e))?;
        if changed == 0 {
            return Err(format!("account id {} not found", id));
        }
        Ok(())
    }

    /// Save / replace the Steam Cookie for an account (local only).
    ///
    /// 用在登录之外还要改 cookie 的场景：市场写操作前补齐 `sessionid`（登录流程只产出
    /// `steamLoginSecure`，而 Steam 市场用 `sessionid` 做 CSRF 校验）。
    pub fn update_steam_cookie(&self, id: i64, cookie: &str) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let changed = conn
            .execute(
                "UPDATE steam_user_trade SET cookie = ?1, updated_at = ?2 WHERE id = ?3",
                params![cookie, now_str(), id],
            )
            .map_err(|e| format!("failed to save Steam cookie: {}", e))?;
        if changed == 0 {
            return Err(format!("account id {} not found", id));
        }
        Ok(())
    }

    /// Enable / disable an account (state 1=启用, 0=禁用).
    pub fn set_state(&self, id: i64, enabled: bool) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let state = if enabled { 1 } else { 0 };
        let changed = conn
            .execute(
                "UPDATE steam_user_trade SET state = ?1, updated_at = ?2 WHERE id = ?3",
                params![state, now_str(), id],
            )
            .map_err(|e| format!("failed to update account state: {}", e))?;
        if changed == 0 {
            return Err(format!("account id {} not found", id));
        }
        Ok(())
    }

    /// Mark one account as the local active account; clear the flag on all others.
    pub fn set_active(&self, id: i64) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "UPDATE steam_user_trade SET is_active = 0",
            [],
        )
        .map_err(|e| format!("failed to clear active account: {}", e))?;
        let changed = conn
            .execute(
                "UPDATE steam_user_trade SET is_active = 1, updated_at = ?1 WHERE id = ?2",
                params![now_str(), id],
            )
            .map_err(|e| format!("failed to set active account: {}", e))?;
        if changed == 0 {
            return Err(format!("account id {} not found", id));
        }
        Ok(())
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

    /// 账号是否启用（state=1）；禁用账号不允许登录/刷新库存。
    pub fn is_enabled(&self, id: i64) -> Result<bool, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let state: i64 = conn
            .query_row(
                "SELECT state FROM steam_user_trade WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(|e| format!("account id {} not found: {}", id, e))?;
        Ok(state != 0)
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
                        amount, tradable, marketable, icon_url, sellprice_fen,
                        buffbuy_fen, buff_sell_num, buff_buy_num, steamsell, steambuy,
                        steambuynum, steamsellnum, steamsell_cny, price_at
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
                    buffbuy_fen: r.get(11)?,
                    buff_sell_num: r.get(12)?,
                    buff_buy_num: r.get(13)?,
                    steamsell: r.get(14)?,
                    steambuy: r.get(15)?,
                    steambuynum: r.get(16)?,
                    steamsellnum: r.get(17)?,
                    steamsell_cny: r.get(18)?,
                    price_at: r.get(19)?,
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

    /// 跨账号读取全部本地库存明细（比价报表用；同名饰品由调用方聚合去重）。
    pub fn all_inventory_items(&self) -> Result<Vec<InventoryItem>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT assetid, classid, instanceid, name, market_name, item_type,
                        amount, tradable, marketable, icon_url, sellprice_fen,
                        buffbuy_fen, buff_sell_num, buff_buy_num, steamsell, steambuy,
                        steambuynum, steamsellnum, steamsell_cny, price_at
                 FROM inventory_item
                 ORDER BY market_name, assetid",
            )
            .map_err(|e| format!("failed to prepare inventory item query: {}", e))?;
        let rows = stmt
            .query_map([], |r| {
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
                    buffbuy_fen: r.get(11)?,
                    buff_sell_num: r.get(12)?,
                    buff_buy_num: r.get(13)?,
                    steamsell: r.get(14)?,
                    steambuy: r.get(15)?,
                    steambuynum: r.get(16)?,
                    steamsellnum: r.get(17)?,
                    steamsell_cny: r.get(18)?,
                    price_at: r.get(19)?,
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
                    icon_url, sellprice_fen, buffbuy_fen, buff_sell_num, buff_buy_num,
                    steamsell, steambuy, steambuynum, steamsellnum, steamsell_cny, price_at, raw_json, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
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
                    item.buffbuy_fen,
                    item.buff_sell_num,
                    item.buff_buy_num,
                    item.steamsell,
                    item.steambuy,
                    item.steambuynum,
                    item.steamsellnum,
                    item.steamsell_cny,
                    item.price_at,
                    item.raw_json,
                    refreshed_at,
                ],
            )
            .map_err(|e| format!("failed to save inventory item: {}", e))?;
        }

        tx.commit()
            .map_err(|e| format!("failed to commit inventory tx: {}", e))
    }

    /// 回填单件饰品的 Steam 盘口最新价与挂单数量（美元美分/数量）；0 表示暂无有效盘口。
    /// `steamsell_cny` 为 Steam 中国区人民币最低在售价（人民币分，精确口径；0=未取到）。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_item_price(
        &self,
        account_id: i64,
        appid: i64,
        assetid: &str,
        steamsell: i64,
        steambuy: i64,
        steambuynum: i64,
        steamsellnum: i64,
        steamsell_cny: i64,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let ts = now_str();
        conn.execute(
            "UPDATE inventory_item
                SET steamsell = ?1, steambuy = ?2, steambuynum = ?3, steamsellnum = ?4,
                    steamsell_cny = ?5, price_at = ?6
              WHERE account_id = ?7 AND appid = ?8 AND assetid = ?9",
            params![
                steamsell,
                steambuy,
                steambuynum,
                steamsellnum,
                steamsell_cny,
                ts,
                account_id,
                appid,
                assetid
            ],
        )
        .map_err(|e| format!("failed to update item price: {}", e))?;
        Ok(())
    }

    /// 回填单件饰品的 BUFF 公开行情（人民币分与挂单量）；0 表示暂无对应挂单。
    /// 不动 Steam 价与 `price_at`；BUFF 查询失败时上层不调用本方法，保留上次值。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_buff_quote(
        &self,
        account_id: i64,
        appid: i64,
        assetid: &str,
        sellprice_fen: i64,
        buffbuy_fen: i64,
        sell_num: i64,
        buy_num: i64,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.execute(
            "UPDATE inventory_item
                SET sellprice_fen = ?1, buffbuy_fen = ?2, buff_sell_num = ?3, buff_buy_num = ?4
              WHERE account_id = ?5 AND appid = ?6 AND assetid = ?7",
            params![
                sellprice_fen,
                buffbuy_fen,
                sell_num,
                buy_num,
                account_id,
                appid,
                assetid
            ],
        )
        .map_err(|e| format!("failed to update buff quote: {}", e))?;
        Ok(())
    }

    /// Persist one Steam orderbook snapshot to the local daily history.
    ///
    /// One row per item per day (`UNIQUE(hashname, ddate)`); the buy/sell first-level
    /// high/low for the day are aggregated from repeated scans. Prices are USD cents.
    /// 表结构与中心 `steam_item_history` 对齐，便于后续同步。
    pub fn save_price_history(
        &self,
        hashname: &str,
        r: &SteamPriceResult,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let today = today_cn();
        let ts = now_str();

        let existing: Option<(i64, i64, i64, i64)> = conn
            .query_row(
                "SELECT steambuymax, steambuymin, steamsellmax, steamsellmin
                 FROM steam_item_history WHERE hashname = ?1 AND ddate = ?2",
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

        let id = format!("{}:{}", today, hashname);
        conn.execute(
            "INSERT INTO steam_item_history (
                id, cid, ddate, hashname, onsalenum, onbuynum,
                steambuymax, steambuymin, steamsellmax, steamsellmin,
                steambuy2, steambuy3, steamsell2, steamsell3,
                steambuynum, steambuynum2, steambuynum3,
                steamsellnum, steamsellnum2, steamsellnum3,
                sellmax, sellmin, sellnum, isdown, upby, uptime, idpk,
                remark, remark2, remark3, remark4, remark5, remark6
             ) VALUES (?1,'',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,0,0,0,0,'scansteam',?20,0,'','','','','','')
             ON CONFLICT(hashname, ddate) DO UPDATE SET
                onsalenum = excluded.onsalenum, onbuynum = excluded.onbuynum,
                steambuymax = excluded.steambuymax, steambuymin = excluded.steambuymin,
                steamsellmax = excluded.steamsellmax, steamsellmin = excluded.steamsellmin,
                steambuy2 = excluded.steambuy2, steambuy3 = excluded.steambuy3,
                steamsell2 = excluded.steamsell2, steamsell3 = excluded.steamsell3,
                steambuynum = excluded.steambuynum, steambuynum2 = excluded.steambuynum2,
                steambuynum3 = excluded.steambuynum3,
                steamsellnum = excluded.steamsellnum, steamsellnum2 = excluded.steamsellnum2,
                steamsellnum3 = excluded.steamsellnum3,
                uptime = excluded.uptime",
            params![
                id, today, hashname,
                r.onsalenum, r.onbuynum,
                bmax, bmin, smax, smin,
                r.steambuy2, r.steambuy3, r.steamsell2, r.steamsell3,
                r.steambuynum, r.steambuynum2, r.steambuynum3,
                r.steamsellnum, r.steamsellnum2, r.steamsellnum3,
                ts,
            ],
        )
        .map_err(|e| format!("failed to save price history: {}", e))?;
        Ok(())
    }

    /// Persist one BUFF daily snapshot to the local BUFF history.
    ///
    /// 一件每天一行（`UNIQUE(hashname, ddate)`）；在售/求购当天最高最低按重复扫描累积，
    /// 表结构与中心 `buff_item_history` 对齐，便于后续同步。价格为人民币分。
    pub fn save_buff_history(
        &self,
        appid: i64,
        hashname: &str,
        buffid: i64,
        sellprice_fen: i64,
        buyprice_fen: i64,
        sellnum: i64,
        buynum: i64,
        steampricecny: i64,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let today = today_cn();
        let ts = now_str();

        let existing: Option<(i64, i64, i64, i64)> = conn
            .query_row(
                "SELECT sellpricemax, sellpricemin, buypricemax, buypricemin
                 FROM buff_item_history WHERE hashname = ?1 AND ddate = ?2",
                params![hashname, today],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|e| format!("failed to read buff history: {}", e))?;

        let (smax, smin, bmax, bmin) = match existing {
            Some((osmax, osmin, obmax, obmin)) => {
                let smax = if sellprice_fen > 0 { osmax.max(sellprice_fen) } else { osmax };
                let smin = if sellprice_fen > 0 && (osmin == 0 || sellprice_fen < osmin) {
                    sellprice_fen
                } else {
                    osmin
                };
                let bmax = if buyprice_fen > 0 { obmax.max(buyprice_fen) } else { obmax };
                let bmin = if buyprice_fen > 0 && (obmin == 0 || buyprice_fen < obmin) {
                    buyprice_fen
                } else {
                    obmin
                };
                (smax, smin, bmax, bmin)
            }
            None => (sellprice_fen, sellprice_fen, buyprice_fen, buyprice_fen),
        };

        let id = format!("{}:{}", today, hashname);
        conn.execute(
            "INSERT INTO buff_item_history (
                id, cid, ddate, hashname, buffid, appid,
                rentprice, rentpricemax, rentpricemin, rentnum,
                sellprice, sellpricemax, sellpricemin, sellnum,
                buyprice, buypricemax, buypricemin, buynum,
                steamprice, steampricecny, isdown, upby, uptime,
                remark, remark2, remark3, remark4, remark5, remark6
             ) VALUES (?1,'',?2,?3,?4,?5, 0,0,0,0, ?6,?7,?8,?9, ?10,?11,?12,?13, 0,?14,0,'buffscan',?15, '','','','','','')
             ON CONFLICT(hashname, ddate) DO UPDATE SET
                buffid = excluded.buffid, appid = excluded.appid,
                sellprice = excluded.sellprice, sellpricemax = excluded.sellpricemax,
                sellpricemin = excluded.sellpricemin, sellnum = excluded.sellnum,
                buyprice = excluded.buyprice, buypricemax = excluded.buypricemax,
                buypricemin = excluded.buypricemin, buynum = excluded.buynum,
                steampricecny = excluded.steampricecny, uptime = excluded.uptime",
            params![
                id, today, hashname, buffid, appid,
                sellprice_fen, smax, smin, sellnum,
                buyprice_fen, bmax, bmin, buynum,
                steampricecny, ts,
            ],
        )
        .map_err(|e| format!("failed to save buff history: {}", e))?;
        Ok(())
    }

    /// Recent daily BUFF history for one item, newest first.
    pub fn buff_history(
        &self,
        hashname: &str,
        limit: i64,
    ) -> Result<Vec<BuffHistoryRow>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT ddate, hashname, sellprice, sellpricemax, sellpricemin, sellnum, buyprice, buypricemax, buypricemin, buynum FROM buff_item_history WHERE hashname = ?1 ORDER BY ddate DESC LIMIT ?2",
            )
            .map_err(|e| format!("failed to prepare buff history query: {}", e))?;
        let rows = stmt
            .query_map(params![hashname, limit], |row| {
                Ok(BuffHistoryRow {
                    ddate: row.get(0)?,
                    hashname: row.get(1)?,
                    sellprice: row.get(2)?,
                    sellpricemax: row.get(3)?,
                    sellpricemin: row.get(4)?,
                    sellnum: row.get(5)?,
                    buyprice: row.get(6)?,
                    buypricemax: row.get(7)?,
                    buypricemin: row.get(8)?,
                    buynum: row.get(9)?,
                })
            })
            .map_err(|e| format!("failed to query buff history: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read buff history row: {}", e))?);
        }
        Ok(out)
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
                "SELECT ddate, hashname, steambuymax, steambuymin, steamsellmax, steamsellmin,
                        steambuy2, steambuy3, steamsell2, steamsell3, onsalenum, onbuynum
                 FROM steam_item_history
                 WHERE hashname = ?1
                 ORDER BY ddate DESC
                 LIMIT ?2",
            )
            .map_err(|e| format!("failed to prepare price history query: {}", e))?;
        let rows = stmt
            .query_map(params![hashname, limit], |row| {
                Ok(PriceHistoryRow {
                    ddate: row.get(0)?,
                    hashname: row.get(1)?,
                    steambuymax: row.get(2)?,
                    steambuymin: row.get(3)?,
                    steamsellmax: row.get(4)?,
                    steamsellmin: row.get(5)?,
                    steambuy2: row.get(6)?,
                    steambuy3: row.get(7)?,
                    steamsell2: row.get(8)?,
                    steamsell3: row.get(9)?,
                    onsalenum: row.get(10)?,
                    onbuynum: row.get(11)?,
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

    /// 用新快照整体替换本地字典（事务：清空后批量写入），并记录版本/校验信息。
    pub fn dict_replace(
        &self,
        entries: &[DictEntry],
        version: i64,
        date: &str,
        sha256: &str,
    ) -> Result<(), String> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("failed to start dict tx: {}", e))?;
        let ts = now_str();

        tx.execute("DELETE FROM item_dict", [])
            .map_err(|e| format!("failed to clear item_dict: {}", e))?;
        for e in entries {
            tx.execute(
                "INSERT INTO item_dict (market_hash_name, cname, buffid, gameid, kind, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    e.market_hash_name,
                    e.cname,
                    e.buffid,
                    e.gameid,
                    e.kind,
                    ts
                ],
            )
            .map_err(|err| format!("failed to insert dict entry '{}': {}", e.market_hash_name, err))?;
        }

        tx.execute(
            "INSERT INTO app_config (key, value) VALUES ('dict_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![version.to_string()],
        )
        .map_err(|e| format!("failed to save dict_version: {}", e))?;
        tx.execute(
            "INSERT INTO app_config (key, value) VALUES ('dict_date', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![date],
        )
        .map_err(|e| format!("failed to save dict_date: {}", e))?;
        tx.execute(
            "INSERT INTO app_config (key, value) VALUES ('dict_count', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![entries.len().to_string()],
        )
        .map_err(|e| format!("failed to save dict_count: {}", e))?;
        tx.execute(
            "INSERT INTO app_config (key, value) VALUES ('dict_sha256', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![sha256],
        )
        .map_err(|e| format!("failed to save dict_sha256: {}", e))?;
        tx.execute(
            "INSERT INTO app_config (key, value) VALUES ('dict_synced_at', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![ts],
        )
        .map_err(|e| format!("failed to save dict_synced_at: {}", e))?;

        tx.commit()
            .map_err(|e| format!("failed to commit dict tx: {}", e))
    }

    /// 按市场标准名查字典条目；无映射返回 `None`。
    pub fn dict_lookup(&self, hashname: &str) -> Result<Option<DictEntry>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT market_hash_name, cname, buffid, gameid, kind
             FROM item_dict WHERE market_hash_name = ?1",
            params![hashname.trim()],
            |r| {
                Ok(DictEntry {
                    market_hash_name: r.get(0)?,
                    cname: r.get(1)?,
                    buffid: r.get(2)?,
                    gameid: r.get(3)?,
                    kind: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("failed to lookup dict: {}", e))
    }

    /// 按 BUFF 商品 id 反查字典条目（名称缺失时回填）。
    pub fn dict_lookup_by_buffid(&self, buffid: i64) -> Result<Option<DictEntry>, String> {
        if buffid <= 0 {
            return Ok(None);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT market_hash_name, cname, buffid, gameid, kind
             FROM item_dict WHERE buffid = ?1 LIMIT 1",
            params![buffid],
            |r| {
                Ok(DictEntry {
                    market_hash_name: r.get(0)?,
                    cname: r.get(1)?,
                    buffid: r.get(2)?,
                    gameid: r.get(3)?,
                    kind: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("failed to lookup dict by buffid: {}", e))
    }

    /// 本地字典状态（条数、覆盖、版本）。
    pub fn dict_status(&self) -> Result<DictStatus, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM item_dict", [], |r| r.get(0))
            .unwrap_or(0);
        let buff_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM item_dict WHERE buffid > 0", [], |r| r.get(0))
            .unwrap_or(0);
        let cfg = |k: &str| -> String {
            conn.query_row("SELECT value FROM app_config WHERE key = ?1", params![k], |r| r.get(0))
                .optional()
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        let version: i64 = cfg("dict_version").parse().unwrap_or(0);
        Ok(DictStatus {
            count,
            buff_count,
            version,
            date: cfg("dict_date"),
            sha256: cfg("dict_sha256"),
            synced_at: cfg("dict_synced_at"),
        })
    }

    /// 快照行确定性主键：与中心 Worker 同口径的 hashname 派生哈希，保证非空且稳定。
    fn basic_row_id(hashname: &str) -> String {
        let mut h: u32 = 0;
        for ch in hashname.chars() {
            h = h.wrapping_mul(31).wrapping_add(ch as u32);
        }
        format!("c{:x}", h)
    }

    /// 用价格快照整体替换本地 basic 现价缓存（事务：清空后批量写入），并记录版本/校验信息。
    ///
    /// 本地 `steam_item_basic` 表结构/列名与中心一致，快照落此表；不另建缓存表，便于后续同步。
    pub fn basic_replace(
        &self,
        entries: &[BasicEntry],
        version: i64,
        date: &str,
        sha256: &str,
    ) -> Result<(), String> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("failed to start basic tx: {}", e))?;
        let ts = now_str();

        tx.execute("DELETE FROM steam_item_basic", [])
            .map_err(|e| format!("failed to clear steam_item_basic: {}", e))?;
        for e in entries {
            tx.execute(
                "INSERT INTO steam_item_basic (
                    id, cid, hashname, gameid, cname, buffid, kind,
                    steamsellmax, steambuymax, sellprice, buyprice, sellnum, buynum,
                    upby, uptime, idpk
                 ) VALUES (?1,'',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'snapshot',?13,0)",
                params![
                    Self::basic_row_id(&e.hashname),
                    e.hashname,
                    e.gameid,
                    e.cname,
                    e.buffid,
                    e.kind,
                    e.steamsellmax,
                    e.steambuymax,
                    e.sellprice,
                    e.buyprice,
                    e.sellnum,
                    e.buynum,
                    ts,
                ],
            )
            .map_err(|err| {
                format!("failed to insert basic entry '{}': {}", e.hashname, err)
            })?;
        }

        let cfg = |k: &str, v: &str| {
            tx.execute(
                "INSERT INTO app_config (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
        };
        cfg("basic_version", &version.to_string())
            .map_err(|e| format!("failed to save basic_version: {}", e))?;
        cfg("basic_date", date)
            .map_err(|e| format!("failed to save basic_date: {}", e))?;
        cfg("basic_count", &entries.len().to_string())
            .map_err(|e| format!("failed to save basic_count: {}", e))?;
        cfg("basic_sha256", sha256)
            .map_err(|e| format!("failed to save basic_sha256: {}", e))?;
        cfg("basic_synced_at", &ts)
            .map_err(|e| format!("failed to save basic_synced_at: {}", e))?;

        tx.commit()
            .map_err(|e| format!("failed to commit basic tx: {}", e))
    }

    /// 按市场标准名查本地 basic 现价缓存；未收录返回 `None`。
    pub fn basic_lookup(&self, hashname: &str) -> Result<Option<BasicQuote>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT hashname, gameid, cname, buffid, kind,
                    steamsellmax, steambuymax, sellprice, buyprice, sellnum, buynum
             FROM steam_item_basic WHERE hashname = ?1",
            params![hashname.trim()],
            |r| {
                Ok(BasicQuote {
                    hashname: r.get(0)?,
                    gameid: r.get(1)?,
                    cname: r.get(2)?,
                    buffid: r.get(3)?,
                    kind: r.get(4)?,
                    steamsellmax: r.get(5)?,
                    steambuymax: r.get(6)?,
                    sellprice: r.get(7)?,
                    buyprice: r.get(8)?,
                    sellnum: r.get(9)?,
                    buynum: r.get(10)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("failed to lookup basic: {}", e))
    }

    /// 本地价格快照缓存状态（条数、版本）。
    pub fn basic_status(&self) -> Result<BasicStatus, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM steam_item_basic", [], |r| r.get(0))
            .unwrap_or(0);
        let cfg = |k: &str| -> String {
            conn.query_row("SELECT value FROM app_config WHERE key = ?1", params![k], |r| r.get(0))
                .optional()
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        let version: i64 = cfg("basic_version").parse().unwrap_or(0);
        Ok(BasicStatus {
            count,
            version,
            date: cfg("basic_date"),
            sha256: cfg("basic_sha256"),
            synced_at: cfg("basic_synced_at"),
        })
    }

    /// 回写一条策略决策（按 algorithm+hashname 幂等 upsert，runcount 累加）。
    /// 结构化明细写入 `lastokinfo` JSON；`decision` 列存摘要，对齐 pro_steam 表口径。
    pub fn upsert_strategy(
        &self,
        rec: &StrategyRecord,
        cooldown_hours: i64,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let now = now_str();
        let nexttime = (cn_now() + chrono::Duration::hours(cooldown_hours))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        let old_runcount: i64 = conn
            .query_row(
                "SELECT runcount FROM steam_strategy_holding WHERE algorithm = ?1 AND hashname = ?2",
                params![rec.algorithm, rec.hashname],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0);
        let runcount = old_runcount + 1;

        let info = serde_json::to_string(&serde_json::json!({
            "tier": rec.tier,
            "direction": rec.direction,
            "s2b": rec.s2b,
            "b2s": rec.b2s,
            "bper": rec.bper,
            "sper": rec.sper,
            "steam_sell_fen": rec.steam_sell_fen,
            "steam_receive_fen": rec.steam_receive_fen,
            "buff_sell_fen": rec.buff_sell_fen,
            "buff_receive_fen": rec.buff_receive_fen,
            "target_sell_fen": rec.target_sell_fen,
            "target_receive_fen": rec.target_receive_fen,
            "cost": rec.cost,
            "buy_price": rec.buy_price,
            "below_floor": rec.below_floor,
            "above_ceiling": rec.above_ceiling,
        }))
        .unwrap_or_default();
        let id = format!("{}:{}", rec.algorithm, rec.hashname);
        conn.execute(
            "INSERT INTO steam_strategy_holding
                (id, hashname, algorithm, price, decision, priority, nexttime, state,
                 runcount, lastruntime, uptime, lastokinfo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 2, ?8, ?9, ?10, ?11)
             ON CONFLICT(algorithm, hashname) DO UPDATE SET
                price = excluded.price, decision = excluded.decision,
                priority = excluded.priority, nexttime = excluded.nexttime, state = 2,
                runcount = excluded.runcount, lastruntime = excluded.lastruntime,
                uptime = excluded.uptime, lastokinfo = excluded.lastokinfo",
            params![
                id,
                rec.hashname,
                rec.algorithm,
                rec.price,
                rec.decision,
                rec.priority,
                nexttime,
                runcount,
                now,
                now,
                info,
            ],
        )
        .map_err(|e| format!("failed to upsert strategy: {}", e))?;
        Ok(())
    }

    /// 读取全部策略决策记录（按优先级降序）。
    pub fn list_strategy(&self) -> Result<Vec<StrategyRecord>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT hashname, algorithm, price, decision, priority, nexttime, state,
                        runcount, lastruntime, uptime, lastokinfo
                 FROM steam_strategy_holding
                 ORDER BY priority DESC, nexttime ASC",
            )
            .map_err(|e| format!("failed to prepare strategy query: {}", e))?;
        let rows = stmt
            .query_map([], |r| {
                let lastok: String = r.get(10).unwrap_or_default();
                let info: serde_json::Value = serde_json::from_str(&lastok).unwrap_or(serde_json::Value::Null);
                let pick = |k: &str, default: f64| {
                    info.get(k).and_then(|v| v.as_f64()).unwrap_or(default)
                };
                Ok(StrategyRecord {
                    hashname: r.get(0)?,
                    algorithm: r.get(1)?,
                    price: r.get(2)?,
                    decision: r.get(3)?,
                    tier: info.get("tier").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    priority: r.get(4)?,
                    nexttime: r.get(5)?,
                    state: r.get(6)?,
                    runcount: r.get(7)?,
                    lastruntime: r.get(8)?,
                    uptime: r.get(9)?,
                    s2b: pick("s2b", 0.0),
                    b2s: pick("b2s", 0.0),
                    bper: pick("bper", 0.0),
                    sper: pick("sper", 0.0),
                    steam_sell_fen: info.get("steam_sell_fen").and_then(|v| v.as_i64()).unwrap_or(0),
                    steam_receive_fen: info.get("steam_receive_fen").and_then(|v| v.as_i64()).unwrap_or(0),
                    buff_sell_fen: info.get("buff_sell_fen").and_then(|v| v.as_i64()).unwrap_or(0),
                    buff_receive_fen: info.get("buff_receive_fen").and_then(|v| v.as_i64()).unwrap_or(0),
                    target_sell_fen: info.get("target_sell_fen").and_then(|v| v.as_i64()).unwrap_or(0),
                    target_receive_fen: info.get("target_receive_fen").and_then(|v| v.as_i64()).unwrap_or(0),
                    cost: info.get("cost").and_then(|v| v.as_i64()).unwrap_or(0),
                    direction: info.get("direction").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    buy_price: info.get("buy_price").and_then(|v| v.as_i64()).unwrap_or(0),
                    below_floor: info.get("below_floor").and_then(|v| v.as_bool()).unwrap_or(false),
                    above_ceiling: info.get("above_ceiling").and_then(|v| v.as_bool()).unwrap_or(false),
                })
            })
            .map_err(|e| format!("failed to query strategy: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read strategy row: {}", e))?);
        }
        Ok(out)
    }

    /// 读取单件底价 / 上限覆盖（人民币分）；无记录时两侧均为 0（继承全局默认）。
    pub fn get_price_limit(&self, hashname: &str) -> Result<(i64, i64), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let row = conn
            .query_row(
                "SELECT floor_fen, ceiling_fen FROM strategy_price_limit WHERE hashname = ?1",
                params![hashname],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(|e| format!("failed to read price limit: {}", e))?;
        Ok(row.unwrap_or((0, 0)))
    }

    /// 保存（或清除）单件底价 / 上限覆盖。传入 0 表示该侧继承全局默认；
    /// 两侧都为 0 时删除该单件记录，避免脏数据。
    pub fn set_price_limit(
        &self,
        hashname: &str,
        floor_fen: i64,
        ceiling_fen: i64,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let floor_fen = floor_fen.max(0);
        let ceiling_fen = ceiling_fen.max(0);
        if floor_fen == 0 && ceiling_fen == 0 {
            conn.execute(
                "DELETE FROM strategy_price_limit WHERE hashname = ?1",
                params![hashname],
            )
            .map_err(|e| format!("failed to clear price limit: {}", e))?;
            return Ok(());
        }
        let now = now_str();
        conn.execute(
            "INSERT INTO strategy_price_limit (hashname, floor_fen, ceiling_fen, uptime)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(hashname) DO UPDATE SET
                floor_fen = excluded.floor_fen,
                ceiling_fen = excluded.ceiling_fen,
                uptime = excluded.uptime",
            params![hashname, floor_fen, ceiling_fen, now],
        )
        .map_err(|e| format!("failed to save price limit: {}", e))?;
        Ok(())
    }

    /// 列出全部单件底价 / 上限覆盖。
    pub fn list_price_limits(&self) -> Result<Vec<PriceLimitView>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT hashname, floor_fen, ceiling_fen FROM strategy_price_limit
                 ORDER BY hashname ASC",
            )
            .map_err(|e| format!("failed to prepare price limit query: {}", e))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(PriceLimitView {
                    hashname: r.get(0)?,
                    floor_fen: r.get(1)?,
                    ceiling_fen: r.get(2)?,
                })
            })
            .map_err(|e| format!("failed to query price limits: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read price limit row: {}", e))?);
        }
        Ok(out)
    }

    /// 取指定账号的 BUFF Cookie 明文（仅本机用于本机订单读取/执行；不回显前端）。
    pub fn buff_cookie_by_id(&self, id: i64) -> Result<String, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        conn.query_row(
            "SELECT cookiebuff FROM steam_user_trade WHERE id = ?1",
            params![id],
            |r| r.get::<_, String>(0),
        )
        .map_err(|e| format!("account id {} not found: {}", id, e))
    }

    /// 用远程快照替换某账号的在售单（先清后插，快照语义；远端已取消的单本地一并移除）。
    pub fn replace_sell_orders(
        &self,
        account_id: i64,
        suser: &str,
        orders: &[SellOrderRecord],
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let now = now_str();
        conn.execute(
            "DELETE FROM buff_order_selling WHERE account_id = ?1",
            params![account_id],
        )
        .map_err(|e| format!("failed to clear sell orders: {}", e))?;
        for o in orders {
            conn.execute(
                "INSERT INTO buff_order_selling
                    (buff_order_id, account_id, suser, assetid, buffid, market_hash_name,
                     buff_sell_price, buff_income, num, uptime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    o.buff_order_id, account_id, suser, o.assetid, o.buffid,
                    o.market_hash_name, o.buff_sell_price, o.buff_income, o.num, now
                ],
            )
            .map_err(|e| format!("failed to insert sell order: {}", e))?;
        }
        Ok(())
    }

    /// 列出在售单；`account_id` 为 None 时返回全部。
    pub fn list_sell_orders(&self, account_id: Option<i64>) -> Result<Vec<SellOrderRecord>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = match account_id {
            Some(_) => conn
                .prepare(
                    "SELECT buff_order_id, account_id, suser, assetid, buffid, market_hash_name,
                            buff_sell_price, buff_income, num, uptime
                     FROM buff_order_selling WHERE account_id = ?1 ORDER BY buff_sell_price ASC",
                )
                .map_err(|e| format!("failed to prepare sell orders query: {}", e))?,
            None => conn
                .prepare(
                    "SELECT buff_order_id, account_id, suser, assetid, buffid, market_hash_name,
                            buff_sell_price, buff_income, num, uptime
                     FROM buff_order_selling ORDER BY account_id, buff_sell_price ASC",
                )
                .map_err(|e| format!("failed to prepare sell orders query: {}", e))?,
        };
        let rows = match account_id {
            Some(id) => stmt
                .query_map(params![id], read_sell_order_row)
                .map_err(|e| format!("failed to query sell orders: {}", e))?,
            None => stmt
                .query_map([], read_sell_order_row)
                .map_err(|e| format!("failed to query sell orders: {}", e))?,
        };
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read sell order row: {}", e))?);
        }
        Ok(out)
    }

    /// 用远端快照替换某账号的 Steam 在售挂单（先清后插，快照语义）。
    pub fn replace_steam_listings(
        &self,
        account_id: i64,
        listings: &[SteamListing],
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let now = now_str();
        conn.execute(
            "DELETE FROM steam_listing WHERE account_id = ?1",
            params![account_id],
        )
        .map_err(|e| format!("failed to clear steam listings: {}", e))?;
        for l in listings {
            conn.execute(
                "INSERT INTO steam_listing
                    (listingid, account_id, suser, assetid, market_hash_name,
                     price_fen, receive_fen, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    l.listingid, account_id, l.suser, l.assetid, l.market_hash_name,
                    l.price_fen, l.receive_fen, now
                ],
            )
            .map_err(|e| format!("failed to insert steam listing: {}", e))?;
        }
        Ok(())
    }

    /// 列出 Steam 在售挂单；`account_id` 为 None 时返回全部。
    pub fn list_steam_listings(
        &self,
        account_id: Option<i64>,
    ) -> Result<Vec<SteamListing>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let sql = "SELECT listingid, account_id, suser, assetid, market_hash_name,
                          price_fen, receive_fen, updated_at
                   FROM steam_listing";
        let mut out = Vec::new();
        match account_id {
            Some(id) => {
                let mut stmt = conn
                    .prepare(&format!("{sql} WHERE account_id = ?1 ORDER BY price_fen ASC"))
                    .map_err(|e| format!("failed to prepare steam listings query: {}", e))?;
                let rows = stmt
                    .query_map(params![id], read_steam_listing_row)
                    .map_err(|e| format!("failed to query steam listings: {}", e))?;
                for row in rows {
                    out.push(row.map_err(|e| format!("failed to read steam listing: {}", e))?);
                }
            }
            None => {
                let mut stmt = conn
                    .prepare(&format!("{sql} ORDER BY account_id, price_fen ASC"))
                    .map_err(|e| format!("failed to prepare steam listings query: {}", e))?;
                let rows = stmt
                    .query_map([], read_steam_listing_row)
                    .map_err(|e| format!("failed to query steam listings: {}", e))?;
                for row in rows {
                    out.push(row.map_err(|e| format!("failed to read steam listing: {}", e))?);
                }
            }
        }
        Ok(out)
    }

    /// 追加一条 Steam 钱包余额快照。
    pub fn save_wallet(
        &self,
        account_id: i64,
        suser: &str,
        balance_fen: i64,
        pending_fen: i64,
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let now = now_str();
        conn.execute(
            "INSERT INTO steam_wallet (account_id, suser, balance_fen, pending_fen, uptime)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![account_id, suser, balance_fen, pending_fen, now],
        )
        .map_err(|e| format!("failed to insert wallet snapshot: {}", e))?;
        Ok(())
    }

    /// 最近一条 Steam 钱包快照。
    pub fn latest_wallet(&self, account_id: i64) -> Result<Option<SteamWallet>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT account_id, suser, balance_fen, pending_fen, uptime
                 FROM steam_wallet WHERE account_id = ?1 ORDER BY idpk DESC LIMIT 1",
            )
            .map_err(|e| format!("failed to prepare wallet query: {}", e))?;
        let mut rows = stmt
            .query_map(params![account_id], read_steam_wallet_row)
            .map_err(|e| format!("failed to query wallet: {}", e))?;
        match rows.next() {
            Some(row) => Ok(Some(
                row.map_err(|e| format!("failed to read wallet row: {}", e))?,
            )),
            None => Ok(None),
        }
    }

    /// 记录一批已从市场消失的挂单（同一账号同一 listingid 只记一次，保留最早那条）。
    pub fn mark_listings_gone(
        &self,
        account_id: i64,
        suser: &str,
        rows: &[SteamListing],
    ) -> Result<usize, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let now = now_str();
        let mut n = 0;
        for l in rows {
            let changed = conn
                .execute(
                    "INSERT OR IGNORE INTO steam_listing_gone
                        (account_id, suser, listingid, assetid, market_hash_name,
                         last_price_fen, last_receive_fen, gone_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        account_id,
                        suser,
                        l.listingid,
                        l.assetid,
                        l.market_hash_name,
                        l.price_fen,
                        l.receive_fen,
                        now
                    ],
                )
                .map_err(|e| format!("failed to insert gone listing: {}", e))?;
            n += changed;
        }
        Ok(n)
    }

    /// 列出已消失的挂单（最新在前）。`updated_at` 存的是消失时间。
    pub fn list_gone_listings(&self, account_id: i64) -> Result<Vec<SteamListing>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT listingid, account_id, suser, assetid, market_hash_name,
                        last_price_fen, last_receive_fen, gone_at
                 FROM steam_listing_gone WHERE account_id = ?1 ORDER BY idpk DESC LIMIT 200",
            )
            .map_err(|e| format!("failed to prepare gone listings query: {}", e))?;
        let rows = stmt
            .query_map(params![account_id], read_steam_listing_row)
            .map_err(|e| format!("failed to query gone listings: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read gone listing: {}", e))?);
        }
        Ok(out)
    }

    /// 追加成交流水（按 `account_id + event_key` 去重，重复刷新不会重复记）。
    /// 返回新增条数。
    pub fn insert_market_events(
        &self,
        account_id: i64,
        suser: &str,
        rows: &[SteamMarketEvent],
    ) -> Result<usize, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let now = now_str();
        let mut n = 0;
        for e in rows {
            let key = market_event_key(
                &e.kind,
                &e.listingid,
                &e.classid,
                &e.instanceid,
                e.time_ms,
            );
            let changed = conn
                .execute(
                    "INSERT OR IGNORE INTO steam_market_event
                        (account_id, suser, kind, event_key, market_hash_name, listingid,
                         classid, instanceid, appid, price_fen, time_ms, event_date, saved_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        account_id,
                        suser,
                        e.kind,
                        key,
                        e.market_hash_name,
                        e.listingid,
                        e.classid,
                        e.instanceid,
                        e.appid,
                        e.price_fen,
                        e.time_ms,
                        event_date_from_ms(e.time_ms),
                        now
                    ],
                )
                .map_err(|e| format!("failed to insert market event: {}", e))?;
            n += changed;
        }
        Ok(n)
    }

    /// 本地成交流水，按时间倒序。
    pub fn list_market_events(
        &self,
        account_id: i64,
        limit: i64,
    ) -> Result<Vec<SteamMarketEvent>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = conn
            .prepare(
                "SELECT kind, market_hash_name, listingid, classid, instanceid,
                        appid, price_fen, time_ms, event_date
                 FROM steam_market_event WHERE account_id = ?1
                 ORDER BY time_ms DESC, idpk DESC LIMIT ?2",
            )
            .map_err(|e| format!("failed to prepare market events query: {}", e))?;
        let rows = stmt
            .query_map(params![account_id, limit.max(1)], read_market_event_row)
            .map_err(|e| format!("failed to query market events: {}", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read market event: {}", e))?);
        }
        Ok(out)
    }

    /// 用远程快照替换某账号的求购单（先清后插，快照语义）。
    pub fn replace_buy_orders(
        &self,
        account_id: i64,
        suser: &str,
        orders: &[BuyOrderRecord],
    ) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let now = now_str();
        conn.execute(
            "DELETE FROM buff_order_buying WHERE account_id = ?1",
            params![account_id],
        )
        .map_err(|e| format!("failed to clear buy orders: {}", e))?;
        for o in orders {
            conn.execute(
                "INSERT INTO buff_order_buying
                    (orderid, account_id, suser, buffid, market_hash_name, myval, num, uptime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    o.orderid, account_id, suser, o.buffid, o.market_hash_name,
                    o.myval, o.num, now
                ],
            )
            .map_err(|e| format!("failed to insert buy order: {}", e))?;
        }
        Ok(())
    }

    /// 列出求购单；`account_id` 为 None 时返回全部。
    pub fn list_buy_orders(&self, account_id: Option<i64>) -> Result<Vec<BuyOrderRecord>, String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| format!("db lock poisoned: {}", e))?;
        let mut stmt = match account_id {
            Some(_) => conn
                .prepare(
                    "SELECT orderid, account_id, suser, buffid, market_hash_name, myval, num, uptime
                     FROM buff_order_buying WHERE account_id = ?1 ORDER BY myval DESC",
                )
                .map_err(|e| format!("failed to prepare buy orders query: {}", e))?,
            None => conn
                .prepare(
                    "SELECT orderid, account_id, suser, buffid, market_hash_name, myval, num, uptime
                     FROM buff_order_buying ORDER BY account_id, myval DESC",
                )
                .map_err(|e| format!("failed to prepare buy orders query: {}", e))?,
        };
        let rows = match account_id {
            Some(id) => stmt
                .query_map(params![id], read_buy_order_row)
                .map_err(|e| format!("failed to query buy orders: {}", e))?,
            None => stmt
                .query_map([], read_buy_order_row)
                .map_err(|e| format!("failed to query buy orders: {}", e))?,
        };
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("failed to read buy order row: {}", e))?);
        }
        Ok(out)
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

    #[test]
    fn cn_timezone_is_fixed_utc_plus_8() {
        // 业务日期/时间戳固定中国时区 +8，不跟随机器本地时区。
        assert_eq!(cn_now().offset().local_minus_utc(), 8 * 3600);
        assert_eq!(today_cn().len(), 10);
    }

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
        let id = store.add("tester", "pwd123", "sdaBase64", "").unwrap();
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
        let id = store.add("loader", "p", "s", "").unwrap();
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
        let id = store.add("inv_user", "p", "s", "").unwrap();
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
                    buffbuy_fen: 0,
                    buff_sell_num: 0,
                    buff_buy_num: 0,
                    steamsell: 0,
                    steambuy: 0,
                    steambuynum: 0,
                    steamsellnum: 0,
                    steamsell_cny: 0,
                    price_at: String::new(),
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
                    buffbuy_fen: 0,
                    buff_sell_num: 0,
                    buff_buy_num: 0,
                    steamsell: 0,
                    steambuy: 0,
                    steambuynum: 0,
                    steamsellnum: 0,
                    steamsell_cny: 0,
                    price_at: String::new(),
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

        // BUFF 公开行情回填（人民币分与挂单量）。
        store.apply_buff_quote(id, 730, "1", 15385, 14600, 8637, 167).unwrap();
        let after_buff = store.inventory_items(id).unwrap();
        let it = after_buff.iter().find(|x| x.assetid == "1").unwrap();
        assert_eq!(it.sellprice_fen, 15385);
        assert_eq!(it.buffbuy_fen, 14600);
        assert_eq!(it.buff_sell_num, 8637);
        assert_eq!(it.buff_buy_num, 167);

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
        store.save_price_history(hashname, &first).unwrap();

        let second = SteamPriceResult {
            steambuy: 71,
            steamsell: 64,
            steambuynum: 9400,
            steamsellnum: 180,
            onsalenum: 180,
            onbuynum: 9400,
            ..Default::default()
        };
        store.save_price_history(hashname, &second).unwrap();

        let rows = store.price_history(hashname, 30).unwrap();
        // One row per item per day.
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        // Day high/low aggregated across the two scans.
        assert_eq!(row.steambuymax, 71);
        assert_eq!(row.steambuymin, 66);
        assert_eq!(row.steamsellmax, 69);
        assert_eq!(row.steamsellmin, 64);
        assert_eq!(row.onsalenum, 180);
        assert_eq!(row.onbuynum, 9400);
    }

    #[test]
    fn basic_snapshot_replace_lookup_and_status() {
        use crate::store::BasicEntry;
        let store = mem_store("basic_snapshot");
        let entries = vec![
            BasicEntry {
                hashname: "AWP | Test (FN)".into(),
                gameid: 730,
                cname: "AWP | 测试".into(),
                buffid: 34123,
                kind: "Rifle".into(),
                steamsellmax: 1234,
                steambuymax: 1100,
                sellprice: 15385,
                buyprice: 14600,
                sellnum: 86,
                buynum: 12,
            },
            BasicEntry {
                hashname: "Recoil Case".into(),
                gameid: 730,
                cname: "".into(),
                buffid: 0,
                kind: String::new(),
                steamsellmax: 45,
                steambuymax: 0,
                sellprice: 620,
                buyprice: 0,
                sellnum: 3,
                buynum: 0,
            },
        ];
        store
            .basic_replace(&entries, 1, "2026-12-18", "abc123")
            .unwrap();

        let quote = store.basic_lookup("AWP | Test (FN)").unwrap().unwrap();
        assert_eq!(quote.sellprice, 15385);
        assert_eq!(quote.buffid, 34123);
        assert_eq!(quote.steambuymax, 1100);

        let missing = store.basic_lookup("No Such Item").unwrap();
        assert!(missing.is_none());

        let status = store.basic_status().unwrap();
        assert_eq!(status.count, 2);
        assert_eq!(status.version, 1);
        assert_eq!(status.date, "2026-12-18");
        assert_eq!(status.sha256, "abc123");

        // 再次替换整体覆盖，旧条目不残留。
        store.basic_replace(&entries[..1], 2, "2026-12-19", "def456").unwrap();
        assert_eq!(store.basic_status().unwrap().count, 1);
        assert!(store.basic_lookup("Recoil Case").unwrap().is_none());
    }

    #[test]
    fn buff_history_one_row_per_day_with_day_extremes() {
        let store = mem_store("buff_history");
        let hashname = "PP-Bizon | Candy Apple (Factory New)";

        store
            .save_buff_history(730, hashname, 12345, 7600, 7200, 9, 4, 0)
            .unwrap();
        store
            .save_buff_history(730, hashname, 12345, 7000, 7500, 7, 6, 0)
            .unwrap();

        let rows = store.buff_history(hashname, 30).unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        // 当前价取第二次；当天极值跨两次扫描累积。
        assert_eq!(row.sellprice, 7000);
        assert_eq!(row.sellpricemax, 7600);
        assert_eq!(row.sellpricemin, 7000);
        assert_eq!(row.buyprice, 7500);
        assert_eq!(row.buypricemax, 7500);
        assert_eq!(row.buypricemin, 7200);
        assert_eq!(row.sellnum, 7);
        assert_eq!(row.buynum, 6);
    }

    #[test]
    fn strategy_upsert_list_runcount_roundtrip() {
        let store = mem_store("strategy_holding");
        let rec = StrategyRecord {
            hashname: "AK-47 | Test (FT)".into(),
            algorithm: "buysell".into(),
            price: 800,
            decision: "成本500分；方向sell_buff".into(),
            tier: "L4-利润潜力".into(),
            priority: 30,
            nexttime: String::new(),
            state: 2,
            runcount: 0,
            lastruntime: String::new(),
            uptime: String::new(),
            s2b: 16.0,
            b2s: 5.0,
            bper: 15.2,
            sper: 2.1,
            steam_sell_fen: 920,
            steam_receive_fen: 800,
            buff_sell_fen: 842,
            buff_receive_fen: 799,
            target_sell_fen: 842,
            target_receive_fen: 799,
            cost: 500,
            direction: "sell_buff".into(),
            buy_price: 0,
            below_floor: false,
            above_ceiling: false,
        };
        store.upsert_strategy(&rec, 48).unwrap();
        store.upsert_strategy(&rec, 48).unwrap(); // 幂等：同一 (algorithm, hashname) 累加 runcount

        let rows = store.list_strategy().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.hashname, rec.hashname);
        assert_eq!(row.priority, 30);
        assert_eq!(row.tier, "L4-利润潜力");
        assert_eq!(row.s2b, 16.0);
        assert_eq!(row.cost, 500);
        assert_eq!(row.direction, "sell_buff");
        assert_eq!(row.runcount, 2);
        assert!(!row.nexttime.is_empty());
    }
}
