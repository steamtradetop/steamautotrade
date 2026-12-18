-- ============================================================
-- buff_item_history - BUFF 扫描结果保存（逐列对齐国内 saas.buff_item_history）
-- 国内为单表；CF 端因 D1 容量按天分表：
--   buff_item_history_YYYYMMDD 由代码 ensure 自动建，7 天 DROP（验证通过数据已入 openscan_verified）。
-- ============================================================
CREATE TABLE IF NOT EXISTS buff_item_history (
    cid TEXT NOT NULL DEFAULT '',                           -- 帐套ID
    ddate TEXT NOT NULL DEFAULT '1900-01-01',               -- 数据日期（每天每商品一行）
    hashname TEXT NOT NULL DEFAULT '',                      -- 饰品哈希名
    buffid INTEGER NOT NULL DEFAULT 0,                      -- BUFF商品ID
    appid INTEGER NOT NULL DEFAULT 730,                     -- 游戏APPID（730=CSGO）
    rentprice INTEGER NOT NULL DEFAULT 0,                   -- 出租价格（分）
    rentpricemax INTEGER NOT NULL DEFAULT 0,                -- 当天出租最高（分）
    rentpricemin INTEGER NOT NULL DEFAULT 0,                -- 当天出租最低（分）
    rentnum INTEGER NOT NULL DEFAULT 0,                     -- 出租数量
    sellprice INTEGER NOT NULL DEFAULT 0,                   -- 在售价格（分）
    sellpricemax INTEGER NOT NULL DEFAULT 0,                -- 当天在售最高（分）
    sellpricemin INTEGER NOT NULL DEFAULT 0,                -- 当天在售最低（分）
    sellnum INTEGER NOT NULL DEFAULT 0,                     -- 在售数量
    buyprice INTEGER NOT NULL DEFAULT 0,                    -- 求购价格（分）
    buypricemax INTEGER NOT NULL DEFAULT 0,                 -- 当天求购最高（分）
    buypricemin INTEGER NOT NULL DEFAULT 0,                 -- 当天求购最低（分）
    buynum INTEGER NOT NULL DEFAULT 0,                      -- 求购数量
    steamprice INTEGER NOT NULL DEFAULT 0,                  -- Steam底价（分）
    steampricecny INTEGER NOT NULL DEFAULT 0,               -- Steam底价人民币（分）
    isdown INTEGER NOT NULL DEFAULT 0,                      -- 是否下架：0=在售,1=下架
    upby TEXT NOT NULL DEFAULT '',                          -- 更新人（=worker名）
    uptime TEXT NOT NULL DEFAULT '1900-01-01 00:00:00.000', -- 更新时间（应用层维护）
    idpk INTEGER PRIMARY KEY AUTOINCREMENT,                 -- 自增主键（同国内）
    id TEXT NOT NULL,                                       -- 雪花ID(19位)
    remark TEXT NOT NULL DEFAULT '',                        -- 预留1
    remark2 TEXT NOT NULL DEFAULT '',                       -- 预留2
    remark3 TEXT NOT NULL DEFAULT '',                       -- 预留3
    remark4 TEXT NOT NULL DEFAULT '',                       -- 预留4
    remark5 TEXT NOT NULL DEFAULT '',                       -- 预留5
    remark6 TEXT NOT NULL DEFAULT ''                        -- 预留6
);

CREATE UNIQUE INDEX IF NOT EXISTS ix_buff_item_history_id ON buff_item_history (id);
CREATE UNIQUE INDEX IF NOT EXISTS u_buff_item_history_hashname_dd ON buff_item_history (hashname, ddate);
