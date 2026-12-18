-- ============================================================
-- item_dict - 本地饰品字典映射表（中心静态快照下发，只读缓存）
-- 来源：中心脚本从 SteamDT /base 生成的 items.json.gz，经 manifest 校验后落库。
-- 字段：
--   market_hash_name  饰品市场标准名（主键，对应 base 的 marketHashName）
--   cname             中文名（base 的 name）
--   buffid            BUFF 商品 id（platformList 中 BUFF 的 itemId；0=无映射）
--   gameid            游戏 ID（730=CS2）
--   kind              物品类型（base 不返回，首版预留，后续由 BUFF 公开 info 补齐）
--   updated_at        最近一次字典同步时间
-- 版本/校验信息存 app_config：dict_version / dict_date / dict_count / dict_sha256 / dict_synced_at
-- ============================================================
CREATE TABLE IF NOT EXISTS item_dict (
    market_hash_name TEXT NOT NULL PRIMARY KEY,
    cname            TEXT NOT NULL DEFAULT '',
    buffid           INTEGER NOT NULL DEFAULT 0,
    gameid           INTEGER NOT NULL DEFAULT 730,
    kind             TEXT NOT NULL DEFAULT '',
    updated_at       TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS idx_item_dict_buffid
    ON item_dict(buffid);
