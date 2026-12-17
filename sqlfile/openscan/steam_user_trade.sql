-- ============================================================
-- steam_user_trade - 本地已绑定 Steam 账号（客户端本地 SQLite）
--
-- 中心侧同名表：pro_steam/data/sqlfile/steam/steam_user_trade.sql。
-- 客户端只保留登录与库存所需的最小子集；中心侧的 cookiebuff/state/kind/owner/
-- remark 等列客户端暂未使用，后续需要时按中心结构补齐，不在本地另起新表。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_user_trade (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    suser      TEXT NOT NULL UNIQUE,          -- 登录名（对齐中心 suser）
    steamid    TEXT NOT NULL DEFAULT '',
    pwd        TEXT NOT NULL DEFAULT '',       -- 本地加密保存
    sda        TEXT NOT NULL DEFAULT '',       -- SDA 备份（本地加密保存）
    cookie     TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT ''         -- 本地最后更新时间
);
