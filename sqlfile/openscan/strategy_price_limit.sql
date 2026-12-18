-- ============================================================
-- strategy_price_limit - 单件饰品的底价 / 上限覆盖（客户端本地，不上传中心）
--
-- 全局默认底线走 app_config（strategy_profile / default_floor_fen / default_ceiling_fen）；
-- 本表按 hashname 做单件覆盖：某件的 floor_fen / ceiling_fen 为 0 时，表示该侧继承全局默认。
-- 单位铁律：金额一律存人民币分（Fen），前端展示再换算为元。
-- ============================================================
CREATE TABLE IF NOT EXISTS strategy_price_limit (
    hashname     TEXT PRIMARY KEY,
    -- 最低卖价（人民币分）；0 = 继承全局默认底价。
    floor_fen    INTEGER NOT NULL DEFAULT 0,
    -- 最高买价（人民币分）；0 = 继承全局默认上限。
    ceiling_fen  INTEGER NOT NULL DEFAULT 0,
    uptime       TEXT NOT NULL DEFAULT ''
);
