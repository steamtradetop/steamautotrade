-- ============================================================
-- steam_item_history - Steam 扫描结果保存（逐列对齐国内 saas.steam_item_history）
-- 国内为单表（每天每商品一行，UNIQUE hashname+ddate）；CF 端因 D1 容量按天分表：
--   steam_item_history_YYYYMMDD 由代码 ensure 自动建，7 天 DROP（验证通过数据已入 openscan_verified）。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_item_history (
    cid TEXT NOT NULL DEFAULT '',                           -- 帐套ID
    ddate TEXT NOT NULL DEFAULT '1900-01-01',               -- 数据日期（每天每商品一行）
    hashname TEXT NOT NULL DEFAULT '',                      -- 饰品哈希名
    onsalenum INTEGER NOT NULL DEFAULT 0,                   -- 在售总数
    onbuynum INTEGER NOT NULL DEFAULT 0,                    -- 求购总数
    steambuymax INTEGER NOT NULL DEFAULT 0,                 -- 当天买一最高（分）
    steambuymin INTEGER NOT NULL DEFAULT 0,                 -- 当天买一最低（分）
    steamsellmax INTEGER NOT NULL DEFAULT 0,                -- 当天卖一最高（分）
    steamsellmin INTEGER NOT NULL DEFAULT 0,                -- 当天卖一最低（分）
    steambuy2 INTEGER NOT NULL DEFAULT 0,                   -- 买二价格（分）
    steambuy3 INTEGER NOT NULL DEFAULT 0,                   -- 买三价格（分）
    steamsell2 INTEGER NOT NULL DEFAULT 0,                  -- 卖二价格（分）
    steamsell3 INTEGER NOT NULL DEFAULT 0,                  -- 卖三价格（分）
    steambuynum INTEGER NOT NULL DEFAULT 0,                 -- 买一数量
    steambuynum2 INTEGER NOT NULL DEFAULT 0,                -- 买二数量
    steambuynum3 INTEGER NOT NULL DEFAULT 0,                -- 买三数量
    steamsellnum INTEGER NOT NULL DEFAULT 0,                -- 卖一数量
    steamsellnum2 INTEGER NOT NULL DEFAULT 0,               -- 卖二数量
    steamsellnum3 INTEGER NOT NULL DEFAULT 0,               -- 卖三数量
    sellmax INTEGER NOT NULL DEFAULT 0,                     -- 当天最高成交（分）
    sellmin INTEGER NOT NULL DEFAULT 0,                     -- 当天最低成交（分）
    sellnum INTEGER NOT NULL DEFAULT 0,                     -- 当天成交量
    isdown INTEGER NOT NULL DEFAULT 0,                      -- 是否下架：0=在售,1=下架
    upby TEXT NOT NULL DEFAULT '',                          -- 更新人（=worker名）
    uptime TEXT NOT NULL DEFAULT '1900-01-01 00:00:00.000', -- 更新时间（应用层维护）
    idpk INTEGER NOT NULL DEFAULT 0,                        -- 国内遗留自增（保持列一致）
    id TEXT NOT NULL PRIMARY KEY,                           -- 雪花ID(19位)
    remark TEXT NOT NULL DEFAULT '',                        -- 预留1
    remark2 TEXT NOT NULL DEFAULT '',                       -- 预留2
    remark3 TEXT NOT NULL DEFAULT '',                       -- 预留3
    remark4 TEXT NOT NULL DEFAULT '',                       -- 预留4
    remark5 TEXT NOT NULL DEFAULT '',                       -- 预留5
    remark6 TEXT NOT NULL DEFAULT ''                        -- 预留6
);

CREATE UNIQUE INDEX IF NOT EXISTS u_steam_item_history_hashname_dd ON steam_item_history (hashname, ddate);
