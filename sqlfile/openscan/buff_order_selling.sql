-- ============================================================
-- buff_order_selling - 本机 BUFF 在架在售单快照（客户端本地，不上传中心）
--
-- 表名/核心列名对齐 pro_steam `buff_order_selling`，便于后续本地↔中心同步；
-- 客户端保留交易改价所需最小子集。金额一律人民币分（Fen），展示再换算元。
-- 读取来源：GET /api/market/sell_order/on_sale（本机已登录账号，需 Cookie）。
-- ============================================================
CREATE TABLE IF NOT EXISTS buff_order_selling (
    idpk              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- BUFF 订单号（唯一）。
    buff_order_id     TEXT NOT NULL UNIQUE,
    -- 本机归属账号（本地账号行 id）。
    account_id        INTEGER NOT NULL DEFAULT 0,
    -- 归属登录名（对齐中心 suser）。
    suser             TEXT NOT NULL DEFAULT '',
    -- 饰品 Steam 库存 assetid。
    assetid           TEXT NOT NULL DEFAULT '',
    -- BUFF 商品编号（对齐中心 buffid）。
    buffid            INTEGER NOT NULL DEFAULT 0,
    -- 饰品名（响应取不到时由本地字典按 buffid 反查）。
    market_hash_name  TEXT NOT NULL DEFAULT '',
    -- 当前挂价（人民币分）。
    buff_sell_price   INTEGER NOT NULL DEFAULT 0,
    -- 预计到手（人民币分）。
    buff_income       INTEGER NOT NULL DEFAULT 0,
    -- 挂单数量。
    num               INTEGER NOT NULL DEFAULT 1,
    uptime            TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS i_buff_selling_account ON buff_order_selling (account_id);
