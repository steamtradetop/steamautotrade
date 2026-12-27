-- ============================================================
-- steam_market_event - Steam 社区市场成交流水（客户端本地）
--
-- 数据来源：/market/actions?q=QueryMyHistory 翻页（新版接口），
--   旧 /market/myhistory/render 已被 Steam 下线。
-- 语义：
--   kind = buy  我买入，price_fen 是买家支付价（分，含手续费）；
--   kind = sell 我卖出，price_fen 是卖家到手价（分，已扣手续费）。
--   两者口径不同，不要直接相加比较，UI 要分开显示。
-- 去重：
--   event_key 由 listingid + kind 拼成（没有 listingid 时退回
--   classid_instanceid + time_ms），UNIQUE(account_id, event_key)，
--   因此重复刷新同一段历史不会产生重复行。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_market_event (
    idpk             INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id       INTEGER NOT NULL DEFAULT 0,
    suser            TEXT NOT NULL DEFAULT '',
    kind             TEXT NOT NULL DEFAULT '',
    event_key        TEXT NOT NULL,
    market_hash_name TEXT NOT NULL DEFAULT '',
    listingid        TEXT NOT NULL DEFAULT '',
    classid          TEXT NOT NULL DEFAULT '',
    instanceid       TEXT NOT NULL DEFAULT '',
    appid            INTEGER NOT NULL DEFAULT 730,
    price_fen        INTEGER NOT NULL DEFAULT 0,
    time_ms          INTEGER NOT NULL DEFAULT 0,
    event_date       TEXT NOT NULL DEFAULT '',
    saved_at         TEXT NOT NULL DEFAULT '',
    UNIQUE (account_id, event_key)
);

CREATE INDEX IF NOT EXISTS i_steam_market_event_account ON steam_market_event (account_id, time_ms DESC);
