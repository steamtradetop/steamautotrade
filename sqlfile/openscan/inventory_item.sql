-- ============================================================
-- inventory_item - 本地库存饰品明细（只读缓存，按账号存储）
-- 本地缓存表；价格口径：
--   sellprice_fen  BUFF 在售最低价（人民币分，0=暂无在售挂单）
--   buffbuy_fen    BUFF 求购最高价（人民币分，0=暂无求购单）
--   buff_sell_num   BUFF 在售挂单数量
--   buff_buy_num   BUFF 求购挂单数量
--   steamsell/steambuy  Steam 公开盘口最新卖一/买一价（美元美分），本地批量估价回填
--   steamsell_cny  Steam 中国区最低在售价（人民币分，priceoverview?currency=23 精确口径；
--                 该端点限流极严，只在单件查询时写，批量估价留 0，策略按汇率折算）
--   price_at       最近一次本地估价时间
-- ============================================================
CREATE TABLE IF NOT EXISTS inventory_item (
    account_id    INTEGER NOT NULL,
    appid         INTEGER NOT NULL,
    contextid     INTEGER NOT NULL,
    assetid       TEXT NOT NULL,
    classid       TEXT NOT NULL DEFAULT '',
    instanceid    TEXT NOT NULL DEFAULT '',
    name          TEXT NOT NULL DEFAULT '',
    market_name   TEXT NOT NULL DEFAULT '',
    item_type     TEXT NOT NULL DEFAULT '',
    amount        INTEGER NOT NULL DEFAULT 1,
    tradable      INTEGER NOT NULL DEFAULT 0,
    marketable    INTEGER NOT NULL DEFAULT 0,
    icon_url      TEXT NOT NULL DEFAULT '',
    sellprice_fen INTEGER NOT NULL DEFAULT 0,
    buffbuy_fen   INTEGER NOT NULL DEFAULT 0,
    buff_sell_num INTEGER NOT NULL DEFAULT 0,
    buff_buy_num  INTEGER NOT NULL DEFAULT 0,
    steamsell     INTEGER NOT NULL DEFAULT 0,
    steambuy      INTEGER NOT NULL DEFAULT 0,
    price_at      TEXT NOT NULL DEFAULT '',
    raw_json      TEXT NOT NULL DEFAULT '',
    updated_at    TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (account_id, appid, contextid, assetid)
);

CREATE INDEX IF NOT EXISTS idx_inventory_item_account
    ON inventory_item(account_id);
