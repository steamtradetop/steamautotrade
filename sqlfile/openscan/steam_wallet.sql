-- ============================================================
-- steam_wallet - 账号 Steam 钱包余额快照（客户端本地，追加式）
--
-- 每次读取余额追加一行，便于看「钱到没到」；不做覆盖，
-- 因此可以对比两次快照之间的入账差额。
-- 金额口径：人民币分（Fen），与在售/上架口径一致。
--   balance_fen 可用余额
--   pending_fen 待处理（刚成交尚未结算的部分）
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_wallet (
    idpk        INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id  INTEGER NOT NULL DEFAULT 0,
    suser       TEXT NOT NULL DEFAULT '',
    balance_fen INTEGER NOT NULL DEFAULT 0,
    pending_fen INTEGER NOT NULL DEFAULT 0,
    uptime      TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS i_steam_wallet_account ON steam_wallet (account_id, idpk);
