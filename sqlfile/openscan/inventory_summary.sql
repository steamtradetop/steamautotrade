-- ============================================================
-- inventory_summary - 本地库存刷新概要（每个账号一行）
-- 本地缓存表，中心侧无对应；库存明细见 inventory_item。
-- ============================================================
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
