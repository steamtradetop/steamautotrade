-- ============================================================
-- steam_listing - 本机账号在 Steam 社区市场的在售挂单快照（客户端本地，不上传中心）
--
-- 读取来源：Steam 市场 /market/ 的 rgItems（本机已登录账号，需 Cookie），
-- 协议动作由 steam-kit 的 KitMarketClient::fetch_sell_orders 完成。
-- 语义是「当前在售快照」：每次全量刷新后整表替换，不做历史留档。
-- 金额口径：人民币分（Fen）。
--   price_fen   买家支付价（Steam 页面显示的挂单价）
--   receive_fen 卖家到手价，receive_fen = price_fen - ceil(price_fen * 15%)，
--               手续费按 Steam 市场 5% + 游戏 10% 估算（与上架接口的入参口径一致）。
-- 一物一单：listingid 唯一；assetid 在同一账号下也应唯一（同一件货不会挂两次）。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_listing (
    idpk              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Steam 市场挂单号（唯一）。
    listingid         TEXT NOT NULL UNIQUE,
    -- 本机归属账号（本地账号行 id）。
    account_id        INTEGER NOT NULL DEFAULT 0,
    -- 归属登录名（对齐中心 suser）。
    suser             TEXT NOT NULL DEFAULT '',
    -- 饰品 Steam 库存 assetid。
    assetid           TEXT NOT NULL DEFAULT '',
    -- market_hash_name。
    market_hash_name  TEXT NOT NULL DEFAULT '',
    -- 买家支付价（人民币分）。
    price_fen         INTEGER NOT NULL DEFAULT 0,
    -- 卖家到手价（人民币分）。
    receive_fen       INTEGER NOT NULL DEFAULT 0,
    -- 本地最后同步时间。
    updated_at        TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS i_steam_listing_account ON steam_listing (account_id);
