-- ============================================================
-- steam_listing_gone - 已从 Steam 市场消失的挂单（客户端本地）
--
-- 每次刷新在售快照时，把「上一份快照里有、这一份里没有」的挂单记进来。
-- 语义边界（重要）：Steam 官方市场接口不直接给出「为什么消失」，
--   消失 = 已成交 或 被手动撤单 或 上架审核未过，本地无法区分，
--   所以这里只记事实（哪条没了、最后一次多少钱），不猜原因。
--   精确的成交流水（谁买的、成交价、手续费）需要单独解析市场的历史页，
--   尚未实现。
-- last_price_fen / last_receive_fen 是消失前最后一次看到的挂单价（人民币分）。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_listing_gone (
    idpk             INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id       INTEGER NOT NULL DEFAULT 0,
    suser            TEXT NOT NULL DEFAULT '',
    listingid        TEXT NOT NULL,
    assetid          TEXT NOT NULL DEFAULT '',
    market_hash_name TEXT NOT NULL DEFAULT '',
    last_price_fen   INTEGER NOT NULL DEFAULT 0,
    last_receive_fen INTEGER NOT NULL DEFAULT 0,
    gone_at          TEXT NOT NULL DEFAULT '',
    UNIQUE (account_id, listingid)
);

CREATE INDEX IF NOT EXISTS i_steam_listing_gone_account ON steam_listing_gone (account_id, idpk);
