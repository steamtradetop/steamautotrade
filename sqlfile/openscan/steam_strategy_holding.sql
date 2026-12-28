-- ============================================================
-- steam_strategy_holding - 策略决策结果表（逐列对齐国内 saas.steam_strategy_holding）
-- 每个 (algorithm, hashname) 一条。本地 buysell 算完决策后回写：
--   price(目标平台建议挂单价,人民币分) / decision(层级|成本|方向|利润率) /
--   lastokinfo(JSON: 两平台各自挂单价/到手价 + s2b/b2s(L4判定) + sper/bper(方向判定) 等明细) /
--   priority(分层优先级) / nexttime(下次可跑时间) / state(状态)。
-- 开源首版不碰账号库存，holdingquantity/盈利等库存相关列保留默认值。
-- 分层（对齐 pro_steam）：
--   L4 利润潜力 48h / L5 有求购 240h / L6 兜底 1080h / 无数据 24h。
-- ============================================================
CREATE TABLE IF NOT EXISTS steam_strategy_holding (
    idpk INTEGER NOT NULL DEFAULT 0,                        -- 国内遗留自增（保持列一致）
    id TEXT NOT NULL PRIMARY KEY,                           -- 雪花ID(19位)
    idworkflow TEXT NOT NULL DEFAULT '',                    -- 工作流实例ID
    cid TEXT NOT NULL DEFAULT '',                           -- 帐套ID
    hashname TEXT NOT NULL DEFAULT '',                      -- 饰品哈希名
    worker TEXT NOT NULL DEFAULT '',                        -- 执行节点（抢占后置位）
    applyreason TEXT NOT NULL DEFAULT '',                   -- 申请/入队原因
    price INTEGER NOT NULL DEFAULT 0,                       -- 指导价：目标平台实际要挂的价（开源版统一人民币分；skip 为 0）。
                                                           -- 注：pro_steam 侧存该平台原单位（Steam美分 / BUFF人民币分），开源版为展示统一折人民币分。
    holdingquantity INTEGER NOT NULL DEFAULT 0,             -- 持仓数量（开源版恒 0，不碰库存）
    currentmonthprofit INTEGER NOT NULL DEFAULT 0,          -- 当月盈利（分）
    profitifaddone INTEGER NOT NULL DEFAULT 0,              -- 加一个的边际收益（分）
    profitifminusone INTEGER NOT NULL DEFAULT 0,            -- 减一个的边际收益（分）
    decision TEXT NOT NULL DEFAULT '',                      -- 决策说明（层级|成本口径|方向|利润率）
    algorithm TEXT NOT NULL DEFAULT 'buysell',              -- 策略名：buysell
    nexttime TEXT NOT NULL DEFAULT '',                      -- 下次可跑时间（now + 分层冷却小时）
    priority INTEGER NOT NULL DEFAULT 0,                    -- 分层优先级：30=L4 / 20=L5 / 10=L6 / 0=无数据
    state INTEGER NOT NULL DEFAULT 0,                       -- 0=待处理 1=执行中 2=完成 3=错误 4=失败终态
    lasterrortime TEXT NOT NULL DEFAULT '',                 -- 最近出错时间
    lastoktime TEXT NOT NULL DEFAULT '',                    -- 最近成功时间
    lasterrinfo TEXT NOT NULL DEFAULT '',                    -- 最近错误信息
    lastokinfo TEXT NOT NULL DEFAULT '',                    -- 最近成功信息（JSON）
    errorcount INTEGER NOT NULL DEFAULT 0,                  -- 连续错误次数
    runcount INTEGER NOT NULL DEFAULT 0,                    -- 累计运行次数
    lastruntime TEXT NOT NULL DEFAULT '',                   -- 最近运行时间
    upby TEXT NOT NULL DEFAULT '',                          -- 更新人
    uptime TEXT NOT NULL DEFAULT '',                        -- 更新时间
    remark TEXT NOT NULL DEFAULT '',                        -- 预留1
    remark2 TEXT NOT NULL DEFAULT '',                       -- 预留2
    remark3 TEXT NOT NULL DEFAULT '',                       -- 预留3
    remark4 TEXT NOT NULL DEFAULT '',                       -- 预留4
    remark5 TEXT NOT NULL DEFAULT '',                        -- 预留5
    remark6 TEXT NOT NULL DEFAULT ''                        -- 预留6
);

CREATE UNIQUE INDEX IF NOT EXISTS ssh_u_alg_hash ON steam_strategy_holding (algorithm, hashname);
CREATE INDEX IF NOT EXISTS ssh_i_alg_state_prio_next ON steam_strategy_holding (algorithm, state, priority, nexttime);
