-- ============================================================
-- buff_order_buying - 本机 BUFF 在挂求购单快照（客户端本地，不上传中心）
--
-- 表名/核心列名对齐 pro_steam `buff_order_buying`，便于后续本地↔中心同步；
-- 客户端保留挂求购所需最小子集。金额一律人民币分（Fen），展示再换算元。
-- 读取来源：GET /api/market/buy_order/wait_supply（本机已登录账号，需 Cookie）。
-- ============================================================
CREATE TABLE IF NOT EXISTS buff_order_buying (
    idpk              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- BUFF 求购订单号（唯一）。
    orderid           TEXT NOT NULL UNIQUE,
    -- 本机归属账号（本地账号行 id）。
    account_id        INTEGER NOT NULL DEFAULT 0,
    -- 归属登录名（对齐中心 suser）。
    suser             TEXT NOT NULL DEFAULT '',
    -- BUFF 商品编号（对齐中心 buffid）。
    buffid            INTEGER NOT NULL DEFAULT 0,
    -- 饰品名（响应取不到时由本地字典按 buffid 反查）。
    market_hash_name  TEXT NOT NULL DEFAULT '',
    -- 自己挂的求购价（人民币分，对齐中心 myval）。
    myval             INTEGER NOT NULL DEFAULT 0,
    -- 求购数量。
    num               INTEGER NOT NULL DEFAULT 1,
    uptime            TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS i_buff_buying_account ON buff_order_buying (account_id);
