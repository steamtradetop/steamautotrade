-- ============================================================
-- steam_user_trade - 本地已绑定交易账号（客户端本地 SQLite）
--
-- 中心侧同名表：pro_steam/data/sqlfile/steam/steam_user_trade.sql。
-- 客户端只保留登录、库存与多账号管理所需的最小子集；中心侧的 owner/
-- remark 等列客户端暂未使用，后续需要时按中心结构补齐，不在本地另起新表。
-- 口径：
--   cookie      Steam 会话 Cookie（登录成功后本地写回）
--   cookiebuff  BUFF 会话 Cookie（本机粘贴保存；开源客户端不发起任何 BUFF 网络请求，
--               校验/登录在中心私有侧）
--   state       1=启用, 0=禁用（对齐中心 state）
--   kind        预留，对齐中心 kind
--   is_active   本地扩展：当前选中账号（中心无对应列）
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_user_trade (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    suser       TEXT NOT NULL UNIQUE,          -- 登录名（对齐中心 suser）
    steamid     TEXT NOT NULL DEFAULT '',
    pwd         TEXT NOT NULL DEFAULT '',       -- 本地加密保存
    sda         TEXT NOT NULL DEFAULT '',       -- SDA 备份（本地加密保存）
    cookie      TEXT NOT NULL DEFAULT '',
    cookiebuff  TEXT NOT NULL DEFAULT '',       -- BUFF Cookie（仅本机保存）
    state       INTEGER NOT NULL DEFAULT 1,     -- 1=启用, 0=禁用
    kind        TEXT NOT NULL DEFAULT '',       -- 预留（对齐中心 kind）
    is_active   INTEGER NOT NULL DEFAULT 0,      -- 本地扩展：当前选中账号
    updated_at  TEXT NOT NULL DEFAULT ''         -- 本地最后更新时间
);
