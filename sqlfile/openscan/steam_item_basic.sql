-- ============================================================
-- steam_item_basic - 物品基础资料表（逐列对齐国内 saas.steam_item_basic）
-- 一个 hashname 一条记录，由 steam_item_history + buff_item_history 聚合维护。
-- 开源版唯一的成本列是 buyrmb：每天算一次刷进本表，为 0 时 buysell 走
--   兜底成本 max(buyprice, steambuymax × usa)（两个平台取最大值）。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_item_basic (
    id TEXT NOT NULL PRIMARY KEY,                           -- 雪花ID(19位)
    cid TEXT NOT NULL DEFAULT '',                           -- 帐套ID
    hashname TEXT NOT NULL DEFAULT '',                      -- 饰品哈希名（唯一）
    gameid INTEGER NOT NULL DEFAULT 730,                    -- 游戏APPID（730=CS2）
    cname TEXT NOT NULL DEFAULT '',                         -- 中文名
    steamsellmax INTEGER NOT NULL DEFAULT 0,                -- Steam 卖一最高（美分）
    steamsellmin INTEGER NOT NULL DEFAULT 0,                -- Steam 卖一最低（美分）
    steambuymax INTEGER NOT NULL DEFAULT 0,                 -- Steam 买一最高（美分）
    steambuymin INTEGER NOT NULL DEFAULT 0,                 -- Steam 买一最低（美分）
    steamsellnum INTEGER NOT NULL DEFAULT 0,                -- Steam 卖一数量
    steambuynum INTEGER NOT NULL DEFAULT 0,                 -- Steam 买一数量（分层 L5 用）
    isdown INTEGER NOT NULL DEFAULT 0,                      -- 是否下架：0=在售,1=下架
    buffid INTEGER NOT NULL DEFAULT 0,                      -- BUFF 商品ID
    sellprice INTEGER NOT NULL DEFAULT 0,                   -- BUFF 在售价（人民币分）
    buyprice INTEGER NOT NULL DEFAULT 0,                    -- BUFF 求购价（人民币分）
    sellnum INTEGER NOT NULL DEFAULT 0,                     -- BUFF 在售数量
    buynum INTEGER NOT NULL DEFAULT 0,                      -- BUFF 求购数量
    rentprice INTEGER NOT NULL DEFAULT 0,                   -- 出租价格（分）
    profit INTEGER NOT NULL DEFAULT 0,                      -- 累计盈利（分）
    kind TEXT NOT NULL DEFAULT '',                          -- 物品类型（csgo_type_weaponcase=武器箱不做BUFF）
    buyrmb INTEGER NOT NULL DEFAULT 0,                      -- 持仓成本（人民币分），每天算一次刷新；0=未算
    upby TEXT NOT NULL DEFAULT '',                          -- 更新人（=worker名）
    uptime TEXT NOT NULL DEFAULT '1900-01-01 00:00:00.000', -- 更新时间（应用层维护）
    idpk INTEGER NOT NULL DEFAULT 0,                        -- 国内遗留自增（保持列一致）
    remark TEXT NOT NULL DEFAULT '',                        -- 预留1
    remark2 TEXT NOT NULL DEFAULT '',                       -- 预留2
    remark3 TEXT NOT NULL DEFAULT '',                       -- 预留3
    remark4 TEXT NOT NULL DEFAULT '',                       -- 预留4
    remark5 TEXT NOT NULL DEFAULT '',                       -- 预留5
    remark6 TEXT NOT NULL DEFAULT ''                        -- 预留6
);

CREATE UNIQUE INDEX IF NOT EXISTS steam_item_basic_u_hashname ON steam_item_basic (hashname);
CREATE INDEX IF NOT EXISTS steam_item_basic_i_gameid ON steam_item_basic (gameid);
