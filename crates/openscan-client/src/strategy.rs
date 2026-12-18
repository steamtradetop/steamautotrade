//! strategy: 本地策略决策纯计算（对齐 pro_steam buysell `save_result` / `calc_profit` 口径）。
//!
//! 首版只做「卖出建议」，不做收购、不做账号分配、不自动下单；决策在客户端本地跑，
//! 中心只汇总上行数据。纯函数，便于单测。
//!
//! 单位铁律：Steam 盘口价为美元美分，BUFF 价为人民币分；汇率 usd_rate 为元/美元。
//! 沿用 pro_steam 口径：Steam 卖一美分 × 汇率 直接折成人民币分（不除 100）。

/// 单侧行情快照（决策输入）。价格单位见字段注释。
#[derive(Debug, Clone, Default)]
pub struct Quote {
    pub hashname: String,
    /// Steam 卖一价（美分）
    pub steamsell: i64,
    /// Steam 买一价（美分）
    pub steambuy: i64,
    /// Steam 买一挂单数量（L5 门槛用）
    pub steambuynum: i64,
    /// Steam 卖一挂单数量
    pub steamsellnum: i64,
    /// BUFF 在售最低价（人民币分）
    pub buffsell: i64,
    /// BUFF 求购最高价（人民币分）
    pub buffbuy: i64,
    /// BUFF 在售挂单数量
    pub buff_sell_num: i64,
    /// BUFF 求购挂单数量
    pub buff_buy_num: i64,
    /// 采购成本（人民币分）；0 = 无采购记录，走兜底成本。
    pub buyrmb: i64,
}

/// 卖出平台倾向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    SellSteam,
    SellBuff,
    Skip,
}

/// 决策结果（本地首版）。
#[derive(Debug, Clone)]
pub struct DecisionResult {
    pub hashname: String,
    pub direction: Direction,
    /// 层级名：L4-利润潜力 / L5-有求购 / L6-兜底 / L6-无数据
    pub tier: String,
    /// 分层优先级：30 / 20 / 10 / 0
    pub priority: i32,
    /// 下次可跑冷却（小时）
    pub cooldown_hours: i64,
    /// 兜底成本（人民币分）
    pub cost: i64,
    /// 卖 BUFF 利润率（%）
    pub s2b: f64,
    /// 卖 Steam 利润率（%）
    pub b2s: f64,
    /// 建议保守卖价（人民币分；0 = 暂无有效卖价）
    pub suggested_price: i64,
    pub reason: String,
}

const STEAM_FEE: f64 = 0.87;
/// 平台倾向阈值：卖 Steam 利润率高出卖 BUFF 这么多才切 Steam。
const PLATFORM_BIAS: f64 = 2.0;

/// 分层参数：(优先级, 冷却小时, 层级名)
const TIER_L4: (i32, i64, &str) = (30, 48, "L4-利润潜力");
const TIER_L5: (i32, i64, &str) = (20, 240, "L5-有求购");
const TIER_L6: (i32, i64, &str) = (10, 1080, "L6-兜底");
const TIER_NONE: (i32, i64, &str) = (0, 24, "L6-无数据");

/// 汇率兜底值（元/美元）；本地未设置且中心取不到时使用。
pub const DEFAULT_USD_RATE: f64 = 5.0;

fn nonempty(v: i64) -> Option<f64> {
    if v > 0 {
        Some(v as f64)
    } else {
        None
    }
}

/// 计算兜底成本（人民币分）：有采购记录用采购成本，否则取 max(BUFF 求购价, Steam 买一×汇率)。
pub fn fallback_cost(q: &Quote, usd_rate: f64) -> i64 {
    if q.buyrmb > 0 {
        return q.buyrmb;
    }
    let steam_side = (q.steambuy as f64 * usd_rate) as i64;
    q.buffbuy.max(steam_side)
}

/// 对单件饰品出决策。`usd_rate` 为元/美元汇率。
pub fn decide(q: &Quote, usd_rate: f64) -> DecisionResult {
    let rate = if usd_rate > 0.0 { usd_rate } else { DEFAULT_USD_RATE };
    let cost = fallback_cost(q, rate);

    // Steam 卖一折人民币分（美分 × 汇率，沿用 pro_steam 口径）。
    let steam_sell_rmb = nonempty(q.steamsell).map(|v| v * rate);
    // 保守卖价：两侧在售取较小者（人民币分）。
    let consv_sell_rmb: Option<f64> = match (nonempty(q.buffsell), steam_sell_rmb) {
        (Some(b), Some(s)) => Some(b.min(s)),
        (Some(b), None) => Some(b),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    };

    // 卖 BUFF 利润率：以 BUFF 求购价为成本基准。
    let s2b = match (nonempty(q.buffbuy), consv_sell_rmb) {
        (Some(buy), Some(consv)) => (consv * STEAM_FEE - buy) / buy * 100.0,
        _ => 0.0,
    };
    // 卖 Steam 利润率：以 Steam 买一为成本基准（BUFF 在售分折美分）。
    let b2s = match nonempty(q.steambuy) {
        Some(steam_buy) => match nonempty(q.buffsell) {
            Some(buff_sell) => (buff_sell / rate - steam_buy) / steam_buy * 100.0,
            None => 0.0,
        },
        None => 0.0,
    };

    // 平台倾向：卖 Steam 利润率明显更高才切 Steam，否则默认卖 BUFF。
    let direction = if consv_sell_rmb.is_none() || cost <= 0 {
        Direction::Skip
    } else if b2s > s2b + PLATFORM_BIAS {
        Direction::SellSteam
    } else {
        Direction::SellBuff
    };

    // 分层判定（对齐 pro_steam save_result）。
    let l4 = q.steamsell >= 100 && (s2b >= 2.0 || b2s >= 8.0);
    let l5 = q.steambuynum >= 3 && (q.steamsell > 100 || q.buffsell > 500);
    let l6 = q.steamsell > 100 || q.buffsell > 500;

    let (priority, cooldown_hours, tier) = if l4 {
        TIER_L4
    } else if l5 {
        TIER_L5
    } else if l6 {
        TIER_L6
    } else {
        TIER_NONE
    };

    let suggested_price = consv_sell_rmb.map(|v| v.round() as i64).unwrap_or(0);

    let reason = format!(
        "成本{}分；卖BUFF利润率{:.1}%；卖Steam利润率{:.1}%；方向{:?}",
        cost, s2b, b2s, direction
    );

    DecisionResult {
        hashname: q.hashname.clone(),
        direction,
        tier: tier.to_string(),
        priority,
        cooldown_hours,
        cost,
        s2b,
        b2s,
        suggested_price,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Quote {
        Quote {
            hashname: "AK-47 | Test (Field-Tested)".into(),
            steamsell: 0,
            steambuy: 0,
            steambuynum: 0,
            steamsellnum: 0,
            buffsell: 0,
            buffbuy: 0,
            buff_sell_num: 0,
            buff_buy_num: 0,
            buyrmb: 0,
        }
    }

    #[test]
    fn tier_l4_profit_potential() {
        // Steam 卖一 150 美分（≥100）；BUFF 在售 800 分、求购 600 分 → s2b=(800×0.87-600)/600=16% ≥2%
        let mut q = base();
        q.steamsell = 150;
        q.steambuy = 120;
        q.buffsell = 800;
        q.buffbuy = 600;
        let r = decide(&q, DEFAULT_USD_RATE);
        assert_eq!(r.tier, "L4-利润潜力");
        assert_eq!(r.priority, 30);
        assert_eq!(r.cooldown_hours, 48);
        assert!(r.s2b >= 2.0);
    }

    #[test]
    fn tier_l5_has_buy_orders() {
        // 求购数量 ≥3，Steam 卖一 120 美分（>100）；利润不达标 → L5
        let mut q = base();
        q.steamsell = 120;
        q.steambuy = 100;
        q.steambuynum = 5;
        q.buffsell = 300;
        q.buffbuy = 256;
        let r = decide(&q, DEFAULT_USD_RATE);
        assert_eq!(r.tier, "L5-有求购");
        assert_eq!(r.priority, 20);
        assert_eq!(r.cooldown_hours, 240);
    }

    #[test]
    fn tier_l6_fallback() {
        // 有量有价但利润/求购都不达标 → L6 兜底
        let mut q = base();
        q.steamsell = 120;
        q.steambuy = 90;
        q.buffsell = 300;
        q.buffbuy = 290;
        let r = decide(&q, DEFAULT_USD_RATE);
        assert_eq!(r.tier, "L6-兜底");
        assert_eq!(r.priority, 10);
        assert_eq!(r.cooldown_hours, 1080);
    }

    #[test]
    fn tier_none_when_no_data() {
        let q = base();
        let r = decide(&q, DEFAULT_USD_RATE);
        assert_eq!(r.tier, "L6-无数据");
        assert_eq!(r.priority, 0);
        assert_eq!(r.cooldown_hours, 24);
        assert_eq!(r.direction, Direction::Skip);
    }

    #[test]
    fn fallback_cost_uses_max_side() {
        let mut q = base();
        q.steambuy = 100; // 100 × 5.0 = 500 分
        q.buffbuy = 300;
        assert_eq!(fallback_cost(&q, DEFAULT_USD_RATE), 500);
        q.buyrmb = 700;
        assert_eq!(fallback_cost(&q, DEFAULT_USD_RATE), 700);
    }

    #[test]
    fn direction_picks_higher_margin_platform() {
        // 卖 Steam 利润率明显更高 → SellSteam
        let mut q = base();
        q.steamsell = 200;
        q.steambuy = 100;
        q.steambuynum = 4;
        q.buffsell = 800;
        q.buffbuy = 750;
        let r = decide(&q, DEFAULT_USD_RATE);
        assert_eq!(r.direction, Direction::SellSteam);
    }
}
