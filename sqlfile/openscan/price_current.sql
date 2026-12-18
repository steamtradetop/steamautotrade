-- ============================================================
-- price_current - 中心行情当前价表（Cloudflare D1，免绑卡免费档）
--
-- 一件饰品一行，只存最新当前价；历史/每日走势留客户端本地 SQLite，
-- 首版不在中心建全量历史表（避免 D1 写额度与存储快速吃满）。
--
-- 字段口径与客户端 `inventory_item` 逐列对齐，便于本地↔中心后续同步：
--   steamsell / steambuy      Steam 公开盘口卖一/买一价（美元美分）
--   sellprice_fen             BUFF 在售最低价（人民币分，0=暂无在售挂单）
--   buffbuy_fen               BUFF 求购最高价（人民币分，0=暂无求购单）
--   buff_sell_num             BUFF 在售挂单数量
--   buff_buy_num              BUFF 求购挂单数量
--   price_at                  最近一次成功估价的中国日期 YYYY-MM-DD（UTC+8），
--                             同时作为"今日是否已覆盖"的去重标记
--   source                    数据来源：center=中心采集，client=客户端上报
--   updated_at                最近更新时间（中国时区，YYYY-MM-DD HH:MM:SS）
--
-- 当日去重（Worker 上报时）：
--   已有记录且 price_at = 今天 → 跳过写入，以中心值为准；
--   无记录 / price_at 非今天   → upsert 本行并写 price_at = 今天。
-- ============================================================
CREATE TABLE IF NOT EXISTS price_current (
    market_hash_name TEXT NOT NULL PRIMARY KEY,
    gameid           INTEGER NOT NULL DEFAULT 730,
    steamsell        INTEGER NOT NULL DEFAULT 0,
    steambuy         INTEGER NOT NULL DEFAULT 0,
    sellprice_fen    INTEGER NOT NULL DEFAULT 0,
    buffbuy_fen      INTEGER NOT NULL DEFAULT 0,
    buff_sell_num    INTEGER NOT NULL DEFAULT 0,
    buff_buy_num     INTEGER NOT NULL DEFAULT 0,
    price_at         TEXT NOT NULL DEFAULT '',
    source           TEXT NOT NULL DEFAULT '',
    updated_at       TEXT NOT NULL DEFAULT ''
);

-- 按游戏筛选预留；主键 market_hash_name 已是查价命中索引。
CREATE INDEX IF NOT EXISTS idx_price_current_gameid
    ON price_current (gameid);
