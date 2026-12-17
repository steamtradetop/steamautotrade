-- ============================================================
-- steam_item_history - Steam 扫描结果每日快照（本地 SQLite 客户端）
--
-- 字段与中心侧 `pro_steam/data/sqlfile/openscan/steam_item_history.sql` 逐列对齐，
-- 便于后续把本地历史同步到中心：每天每饰品一行（UNIQUE hashname+ddate），
-- 买/卖一价记当天最高/最低，第二/三档价格与各档数量随最新一次扫描刷新。
-- 价格单位：USD 美分（与中心 scansteam 口径一致，不在此换算人民币）。
--
-- 本地客户端不涉及：中心成交（sellmax/sellmin/sellnum）、下架标记之外的
-- 帐套/雪花 ID 等列保留同名空默认值，便于结构对齐。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_item_history (
    cid TEXT NOT NULL DEFAULT '',                           -- 帐套ID（本地留空）
    ddate TEXT NOT NULL DEFAULT '1900-01-01',               -- 数据日期（每天每饰品一行）
    hashname TEXT NOT NULL DEFAULT '',                      -- 饰品哈希名
    gameid INTEGER NOT NULL DEFAULT 730,                    -- 游戏ID（本地扩展列，对齐中心 basic.gameid）
    onsalenum INTEGER NOT NULL DEFAULT 0,                   -- 在售总数
    onbuynum INTEGER NOT NULL DEFAULT 0,                    -- 求购总数
    steambuymax INTEGER NOT NULL DEFAULT 0,                 -- 当天买一最高（美分）
    steambuymin INTEGER NOT NULL DEFAULT 0,                 -- 当天买一最低（美分）
    steamsellmax INTEGER NOT NULL DEFAULT 0,                 -- 当天卖一最高（美分）
    steamsellmin INTEGER NOT NULL DEFAULT 0,                -- 当天卖一最低（美分）
    steambuy2 INTEGER NOT NULL DEFAULT 0,                   -- 买二价格（美分）
    steambuy3 INTEGER NOT NULL DEFAULT 0,                   -- 买三价格（美分）
    steamsell2 INTEGER NOT NULL DEFAULT 0,                  -- 卖二价格（美分）
    steamsell3 INTEGER NOT NULL DEFAULT 0,                   -- 卖三价格（美分）
    steambuynum INTEGER NOT NULL DEFAULT 0,                 -- 买一数量
    steambuynum2 INTEGER NOT NULL DEFAULT 0,                -- 买二数量
    steambuynum3 INTEGER NOT NULL DEFAULT 0,                -- 买三数量
    steamsellnum INTEGER NOT NULL DEFAULT 0,                -- 卖一数量
    steamsellnum2 INTEGER NOT NULL DEFAULT 0,                -- 卖二数量
    steamsellnum3 INTEGER NOT NULL DEFAULT 0,                -- 卖三数量
    sellmax INTEGER NOT NULL DEFAULT 0,                     -- 当天最高成交（本地无，留空对齐）
    sellmin INTEGER NOT NULL DEFAULT 0,                     -- 当天最低成交（本地无，留空对齐）
    sellnum INTEGER NOT NULL DEFAULT 0,                     -- 当天成交量（本地无，留空对齐）
    isdown INTEGER NOT NULL DEFAULT 0,                       -- 是否下架：0=在售,1=下架
    upby TEXT NOT NULL DEFAULT '',                           -- 更新来源（=scansteam）
    uptime TEXT NOT NULL DEFAULT '1900-01-01 00:00:00',     -- 更新时间（应用层维护）
    idpk INTEGER NOT NULL DEFAULT 0,                         -- 兼容自增（保持列一致）
    id TEXT NOT NULL PRIMARY KEY,                           -- 本地唯一ID
    remark TEXT NOT NULL DEFAULT '',
    remark2 TEXT NOT NULL DEFAULT '',
    remark3 TEXT NOT NULL DEFAULT '',
    remark4 TEXT NOT NULL DEFAULT '',
    remark5 TEXT NOT NULL DEFAULT '',
    remark6 TEXT NOT NULL DEFAULT ''
);

CREATE UNIQUE INDEX IF NOT EXISTS u_steam_item_history_hashname_dd
    ON steam_item_history (hashname, ddate);
