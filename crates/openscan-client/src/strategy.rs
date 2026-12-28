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
    /// Steam 中国区最低在售价（人民币分，精确口径；0 = 未取到）
    /// 有值时优先用它，不再用 `steamsell × 汇率` 折算。
    pub steamsell_cny: i64,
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

/// 卖出改价目标判定（纯计算；跟到 BUFF 现价平，不主动杀价、不做 ±0.01 挪步）。
///
/// 口径（客户拍板）：
/// - 目标价 = BUFF 最低在售现价（人民币分）；
/// - 现价 ≥ 用户最低价才跟；现价低于最低价 → 不卖、不改；
/// - 当前挂价已不高于现价（自己排前或持平）→ 保持，不主动提价；
/// - 无现价数据 → 不动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SellAdjustAction {
    /// 无现价数据，不动。
    NoQuote,
    /// 现价低于用户最低价，避免贱卖，不动。
    BelowFloor {
        market_fen: i64,
        floor_fen: i64,
    },
    /// 当前挂价已不高于现价，保持不动（不主动提价）。
    KeepOwn {
        target_fen: i64,
        current_fen: i64,
    },
    /// 目标价与当前挂价一致，无需改。
    Same {
        target_fen: i64,
    },
    /// 需要降价到目标价（跟到现价平，不低于现价）。
    Change {
        target_fen: i64,
        current_fen: i64,
    },
}

/// 计算单件在售单的改价目标。
///
/// `current_fen`：当前挂价（人民币分）；`market_sell_fen`：BUFF 最低在售现价（人民币分）；
/// `floor_fen`：用户最低价（人民币分；0 = 不限）。
pub fn plan_sell_adjust(
    current_fen: i64,
    market_sell_fen: i64,
    floor_fen: i64,
) -> SellAdjustAction {
    if market_sell_fen <= 0 {
        return SellAdjustAction::NoQuote;
    }
    if floor_fen > 0 && market_sell_fen < floor_fen {
        return SellAdjustAction::BelowFloor {
            market_fen: market_sell_fen,
            floor_fen,
        };
    }
    if current_fen > 0 && market_sell_fen > current_fen {
        return SellAdjustAction::KeepOwn {
            target_fen: market_sell_fen,
            current_fen,
        };
    }
    if market_sell_fen == current_fen {
        return SellAdjustAction::Same {
            target_fen: market_sell_fen,
        };
    }
    SellAdjustAction::Change {
        target_fen: market_sell_fen,
        current_fen,
    }
}

/// 买入跟价目标判定（纯计算；跟到 BUFF 最高求购价平，不主动抬价追高）。
///
/// 口径（客户拍板）：
/// - 目标价 = BUFF 最高求购现价（人民币分）；
/// - 现价 ≤ 用户最高价才跟；现价高于最高价 → 不收、不改；
/// - 自己出价已不低于市场最高买单 → 保持，不抬价追高；
/// - 无现价数据 → 不动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuyAdjustAction {
    /// 无现价数据，不动。
    NoQuote,
    /// 现价高于用户最高价，避免追高，不收。
    AboveCeiling {
        market_fen: i64,
        ceiling_fen: i64,
    },
    /// 自己出价已不低于市场最高买单，保持不动。
    KeepOwn {
        target_fen: i64,
        current_fen: i64,
    },
    /// 目标价与当前出价一致，无需改。
    Same {
        target_fen: i64,
    },
    /// 需要调整到目标价（跟到现价平）。
    Change {
        target_fen: i64,
        current_fen: i64,
    },
}

/// 计算单件求购单的跟价目标。
///
/// `current_fen`：自己挂的求购价（人民币分）；`market_buy_fen`：BUFF 最高求购现价（人民币分）；
/// `ceiling_fen`：用户最高价（人民币分；0 = 不限）。
pub fn plan_buy_adjust(
    current_fen: i64,
    market_buy_fen: i64,
    ceiling_fen: i64,
) -> BuyAdjustAction {
    if market_buy_fen <= 0 {
        return BuyAdjustAction::NoQuote;
    }
    if ceiling_fen > 0 && market_buy_fen > ceiling_fen {
        return BuyAdjustAction::AboveCeiling {
            market_fen: market_buy_fen,
            ceiling_fen,
        };
    }
    if current_fen > 0 && market_buy_fen < current_fen {
        return BuyAdjustAction::KeepOwn {
            target_fen: market_buy_fen,
            current_fen,
        };
    }
    if market_buy_fen == current_fen {
        return BuyAdjustAction::Same {
            target_fen: market_buy_fen,
        };
    }
    BuyAdjustAction::Change {
        target_fen: market_buy_fen,
        current_fen,
    }
}

/// 单件底价 / 上限（人民币分）；0 表示该侧不限（继承全局默认后仍为 0）。
#[derive(Debug, Clone, Copy, Default)]
pub struct PriceLimits {
    /// 最低卖价（人民币分）；建议卖价低于此值则不建议挂出。
    pub floor_fen: i64,
    /// 最高买价（人民币分）；买入参考价高于此值则不建议买。
    pub ceiling_fen: i64,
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
    /// 卖 BUFF 利润率（%；L4 判定用，口径同 pro_steam `s2b_profit`）
    pub s2b: f64,
    /// 卖 Steam 利润率（%；L4 判定用，口径同 pro_steam `b2s_profit`）
    pub b2s: f64,
    /// 卖 BUFF 到手利润率（%；以兜底成本为基准，口径同 `bper`）
    pub bper: f64,
    /// 卖 Steam 到手利润率（%；以兜底成本为基准，口径同 `sper`）——方向判定用它
    pub sper: f64,
    /// 建议保守卖价（人民币分；两侧在售价取较小者，用于筛选与底价拦截）
    pub suggested_price: i64,
    /// Steam 侧建议挂单价（人民币分，买家实付 = 当前卖一价）
    pub steam_sell_fen: i64,
    /// Steam 侧该挂单价对应的卖家到手（人民币分，×0.87）
    pub steam_receive_fen: i64,
    /// BUFF 侧建议挂单价（人民币分，= 当前在售最低价）
    pub buff_sell_fen: i64,
    /// BUFF 侧该挂单价对应的卖家到手（人民币分，×0.95）
    pub buff_receive_fen: i64,
    /// 目标平台（direction 指向的平台）建议挂单价（人民币分）。
    pub target_sell_fen: i64,
    /// 目标平台建议挂单价对应的到手价（人民币分）。
    pub target_receive_fen: i64,
    /// 买入参考价（人民币分；0 = 暂无有效买入盘口）。
    pub buy_price: i64,
    /// 建议卖价低于客户底价 → 不建议挂出。
    pub below_floor: bool,
    /// 买入参考价高于客户上限 → 不建议买。
    pub above_ceiling: bool,
    pub reason: String,
}

/// Steam 手续费：卖家到手 87%（对齐 pro_steam `STEAM_FEE`）。
const STEAM_FEE: f64 = 0.87;
/// BUFF 手续费：卖家到手 95%（对齐 pro_steam `BUFF_FEE`）。
const BUFF_FEE: f64 = 0.95;
/// 平台倾向阈值：卖 Steam 利润率高出卖 BUFF 这么多才切 Steam。
const PLATFORM_BIAS: f64 = 2.0;

/// 分层参数：(优先级, 冷却小时, 层级名)
const TIER_L4: (i32, i64, &str) = (30, 48, "L4-利润潜力");
const TIER_L5: (i32, i64, &str) = (20, 240, "L5-有求购");
const TIER_L6: (i32, i64, &str) = (10, 1080, "L6-兜底");
const TIER_NONE: (i32, i64, &str) = (0, 24, "L6-无数据");

/// 汇率兜底值（元/美元）；仅当拿不到 Steam 中国区精确人民币价时才用于折算。
///
/// 实测校准（2026-12-27，`priceoverview` currency=1 vs currency=23 逐件比对）：
/// Steam 中国区价 / 美国区价 ≈ 6.6–7.0（Kilowatt 6.6、Recoil 6.67、Bizon 6.8、
/// Dreams & Nightmares 6.74、Negev 6.9、涂鸦 7.0）。取 6.8 作兜底，别写 5.0 那种旧口径
/// —— 5.0 会让 Steam 侧价格系统性低估 30%，挂单直接亏。
pub const DEFAULT_USD_RATE: f64 = 6.8;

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

/// 对单件饰品出决策（无底线 / 上限限制，沿用默认空限制）。`usd_rate` 为元/美元汇率。
pub fn decide(q: &Quote, usd_rate: f64) -> DecisionResult {
    decide_with_limits(q, usd_rate, PriceLimits::default())
}

/// 对单件饰品出决策，带客户自定义底价 / 上限拦截。
///
/// 底线拦截只做标记与方向收敛：建议卖价低于底价则转为观望；买入参考价高于上限则标记。
/// 不在此做固定 ±0.01 的跟价挪步；跟价步长留待执行阶段按比例 / 阈值计算。
pub fn decide_with_limits(
    q: &Quote,
    usd_rate: f64,
    limits: PriceLimits,
) -> DecisionResult {
    let rate = if usd_rate > 0.0 { usd_rate } else { DEFAULT_USD_RATE };
    let cost = fallback_cost(q, rate);

    // Steam 卖一折人民币分：优先用 `priceoverview?currency=23` 的精确人民币价；
    // 没取到才退回「美分 × 汇率」近似（沿用 pro_steam 口径）。
    let steam_sell_rmb = if q.steamsell_cny > 0 {
        Some(q.steamsell_cny as f64)
    } else {
        nonempty(q.steamsell).map(|v| v * rate)
    };
    // 保守卖价：两侧在售取较小者（人民币分）。
    let consv_sell_rmb: Option<f64> = match (nonempty(q.buffsell), steam_sell_rmb) {
        (Some(b), Some(s)) => Some(b.min(s)),
        (Some(b), None) => Some(b),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    };

    // 买入参考价：两侧买入盘口取较小有效者（人民币分）。
    let steam_buy_rmb = nonempty(q.steambuy).map(|v| v * rate);
    let buy_price: Option<f64> = match (nonempty(q.buffbuy), steam_buy_rmb) {
        (Some(b), Some(s)) => Some(b.min(s)),
        (Some(b), None) => Some(b),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    };

    // 卖 BUFF 利润率（L4 判定用；口径同 pro_steam `s2b_profit`，但卖出价改用它自己的平台价）：
    // 成本 = BUFF 求购价，卖出 = Steam 卖一折人民币 × 0.87。
    //
    // 与 pro_steam `save_result.rs` 的差异（刻意）：那边用 consv_sell_rmb（两侧在售取小）当卖出价，
    // 会把跨平台利差直接抹平——实测 Dreams：BUFF 求购 500 分 / Steam 卖一 104 美分(707 分)，
    // 按各自平台价是 +23%，按取小却算成 -12.8%，导致 L4 层永远不触发，挂单价也会被压到低的那一侧
    // （本机真实踩过：Dreams 按 200 分挂上即被秒扫，白送 1.9 元/件）。
    let s2b = match (nonempty(q.buffbuy), steam_sell_rmb) {
        (Some(buy), Some(steam_sell)) => (steam_sell * STEAM_FEE - buy) / buy * 100.0,
        _ => 0.0,
    };
    // 卖 Steam 利润率（L4 判定用，对齐 b2s_profit）：以 Steam 买一为成本基准。
    let b2s = match nonempty(q.steambuy) {
        Some(steam_buy) => match nonempty(q.buffsell) {
            Some(buff_sell) => (buff_sell / rate - steam_buy) / steam_buy * 100.0,
            None => 0.0,
        },
        None => 0.0,
    };

    // ============ 两平台各自的价格与利润率（口径对齐 pro_steam calc_profit_calc）============
    // 卖一件东西挂在哪个平台，价格就得按那个平台定，跨平台取小数没有意义。
    // Steam：挂 = 卖一价（买家实付），卖家到手 ×0.87；BUFF：挂 = 在售最低价，到手 ×0.95。
    let steam_sell_fen = steam_sell_rmb.map(|v| v.round() as i64).unwrap_or(0);
    let steam_receive_fen = if steam_sell_fen > 0 {
        (steam_sell_fen as f64 * STEAM_FEE).floor() as i64
    } else {
        0
    };
    let buff_sell_fen = nonempty(q.buffsell).map(|v| v.round() as i64).unwrap_or(0);
    let buff_receive_fen = if buff_sell_fen > 0 {
        (buff_sell_fen as f64 * BUFF_FEE).floor() as i64
    } else {
        0
    };

    // bper（卖 BUFF 利润率）/ sper（卖 Steam 利润率）：成本基准 = 兜底成本，
    // 分子是各自平台扣完手续费后的到手价（真正能拿到手的钱）。
    let bper = if cost > 0 && buff_receive_fen > 0 {
        (buff_receive_fen - cost) as f64 / cost as f64 * 100.0
    } else {
        0.0
    };
    let sper = if cost > 0 && steam_receive_fen > 0 {
        (steam_receive_fen - cost) as f64 / cost as f64 * 100.0
    } else {
        0.0
    };

    let suggested_price = consv_sell_rmb.map(|v| v.round() as i64).unwrap_or(0);
    let buy_price_i64 = buy_price.map(|v| v.round() as i64).unwrap_or(0);

    // 客户底线 / 上限拦截（0 = 不限）。
    let below_floor = limits.floor_fen > 0 && suggested_price > 0 && suggested_price < limits.floor_fen;
    let above_ceiling = limits.ceiling_fen > 0 && buy_price_i64 > 0 && buy_price_i64 > limits.ceiling_fen;

    // 平台倾向（对齐 calc_profit_calc 的 platform 判定）：
    // Steam 到手利润率要高出 BUFF 这么多才切 Steam，否则留 BUFF（steam 号口径）。
    let direction = if below_floor {
        Direction::Skip
    } else if consv_sell_rmb.is_none() || cost <= 0 {
        Direction::Skip
    } else if sper > bper + PLATFORM_BIAS {
        Direction::SellSteam
    } else {
        Direction::SellBuff
    };

    // 目标平台：要挂的价格与该价对应的到手价（人民币分）。
    let (target_sell_fen, target_receive_fen) = match direction {
        Direction::SellSteam => (steam_sell_fen, steam_receive_fen),
        Direction::SellBuff => (buff_sell_fen, buff_receive_fen),
        Direction::Skip => (0, 0),
    };

    // 分层判定（对齐 pro_steam save_result）。
    // 离群护栏：单侧盘口抓错（例如抓到别的阶位/别的磨损）会把利润率顶到几百 %，
    // 这种数据不能直接抬成 L4 优先单，先按 L6 挂着等人工看。100% 足够宽松（真实跨平台利差多在 15~40%）。
    let l4_profit_plausible = (s2b >= 2.0 && s2b <= 100.0) || (b2s >= 8.0 && b2s <= 100.0);
    let l4 = q.steamsell >= 100 && l4_profit_plausible;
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

    let mut reason = format!(
        "成本{}分；Steam挂{}分(到手{})利润率{:.1}%；BUFF挂{}分(到手{})利润率{:.1}%；方向{:?}",
        cost, steam_sell_fen, steam_receive_fen, sper, buff_sell_fen, buff_receive_fen, bper, direction
    );
    if below_floor {
        reason = format!("建议卖价{}分低于底价{}分，不建议挂出", suggested_price, limits.floor_fen);
    } else if above_ceiling {
        reason = format!("买入参考价{}分高于上限{}分，不建议买", buy_price_i64, limits.ceiling_fen);
    }

    DecisionResult {
        hashname: q.hashname.clone(),
        direction,
        tier: tier.to_string(),
        priority,
        cooldown_hours,
        cost,
        s2b,
        b2s,
        sper,
        bper,
        suggested_price,
        steam_sell_fen,
        steam_receive_fen,
        buff_sell_fen,
        buff_receive_fen,
        target_sell_fen,
        target_receive_fen,
        buy_price: buy_price_i64,
        below_floor,
        above_ceiling,
        reason,
    }
}

/// 跨平台比价报表的纯计算指标（本地已扫价饰品，买卖双向）。
/// 单位铁律同 `Quote`：Steam 盘口为美分，BUFF 价为人民币分；`buy_steam_rmb_fen` 为 Steam 买一折人民币分。
#[derive(Debug, Clone, Default)]
pub struct CompareMetrics {
    pub steamsell: i64,
    pub steambuy: i64,
    pub steamsellnum: i64,
    pub steambuynum: i64,
    pub buffsell: i64,
    pub buffbuy: i64,
    pub buff_sell_num: i64,
    pub buff_buy_num: i64,
    /// 卖 BUFF 利润率（%）
    pub sell_buff_pct: f64,
    /// 卖 Steam 利润率（%）
    pub sell_steam_pct: f64,
    /// 卖出侧最优利润率（%，两侧取大）
    pub sell_best_pct: f64,
    /// 保守建议卖价（人民币分；0 = 暂无有效卖价）
    pub suggested_sell_fen: i64,
    /// BUFF 求购价（人民币分）
    pub buy_buff_fen: i64,
    /// Steam 买一折人民币分
    pub buy_steam_rmb_fen: i64,
    /// 买入参考价（两侧买入取小，人民币分）
    pub buy_best_fen: i64,
    /// 两侧买入价差（%，高侧相对低侧的空间）
    pub buy_spread_pct: f64,
    /// 买入价较高一侧：`buff` / `steam` / 空（无买入盘口）
    pub buy_high_side: String,
    pub has_sell: bool,
    pub has_buy: bool,
}

/// 基于单件行情算双向比价指标。卖出侧复用 `decide` 口径，买入侧补两侧买入价差。
pub fn compare_metrics(q: &Quote, usd_rate: f64) -> CompareMetrics {
    let rate = if usd_rate > 0.0 { usd_rate } else { DEFAULT_USD_RATE };
    let d = decide(q, rate);

    let steam_buy_rmb = nonempty(q.steambuy)
        .map(|v| (v * rate).round() as i64)
        .unwrap_or(0);

    let (buy_best_fen, buy_spread_pct, buy_high_side) =
        match (nonempty(q.buffbuy), nonempty(steam_buy_rmb)) {
            (Some(b), Some(s)) => {
                let (high, low, side) = if b >= s { (b, s, "buff") } else { (s, b, "steam") };
                let spread = if low > 0.0 { (high - low) / low * 100.0 } else { 0.0 };
                (low.round() as i64, spread, side.to_string())
            }
            (Some(b), None) => (b.round() as i64, 0.0, "buff".to_string()),
            (None, Some(s)) => (s.round() as i64, 0.0, "steam".to_string()),
            (None, None) => (0, 0.0, String::new()),
        };

    let sell_best_pct = d.s2b.max(d.b2s);
    let has_sell = q.buffsell > 0 || q.steamsell > 0 || q.steamsell_cny > 0;
    let has_buy = q.buffbuy > 0 || q.steambuy > 0;

    CompareMetrics {
        steamsell: q.steamsell,
        steambuy: q.steambuy,
        steamsellnum: q.steamsellnum,
        steambuynum: q.steambuynum,
        buffsell: q.buffsell,
        buffbuy: q.buffbuy,
        buff_sell_num: q.buff_sell_num,
        buff_buy_num: q.buff_buy_num,
        sell_buff_pct: d.s2b,
        sell_steam_pct: d.b2s,
        sell_best_pct,
        suggested_sell_fen: d.suggested_price,
        buy_buff_fen: q.buffbuy,
        buy_steam_rmb_fen: steam_buy_rmb,
        buy_best_fen,
        buy_spread_pct,
        buy_high_side,
        has_sell,
        has_buy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Quote {
        Quote {
            hashname: "AK-47 | Test (Field-Tested)".into(),
            steamsell: 0,
            steamsell_cny: 0,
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
        // BUFF 求购远高于 Steam 卖一折算 → s2b 为负，不进 L4，只按求购数量进 L5
        q.buffbuy = 900;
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
        q.buffbuy = 1000;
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
        q.steambuy = 100; // 100 美分 × 6.8 = 680 分
        q.buffbuy = 300;
        assert_eq!(fallback_cost(&q, DEFAULT_USD_RATE), 680);
        q.buyrmb = 700;
        assert_eq!(fallback_cost(&q, DEFAULT_USD_RATE), 700);
    }

    #[test]
    fn cny_price_overrides_usd_rate() {
        // 有精确人民币价时，卖一折人民币不再用汇率折算，避免 30% 量级的误差。
        let mut q = base();
        q.steamsell = 104; // 美元美分 → 汇率折算约 707 分
        q.steamsell_cny = 701; // 精确价 701 分
        assert_eq!(decide(&q, DEFAULT_USD_RATE).suggested_price, 701);
        q.steamsell_cny = 0;
        // 精确价缺失时退回汇率折算（取两侧较小者，BUFF 价为 0 时即 Steam 侧）。
        q.buffsell = 0;
        assert_eq!(
            decide(&q, DEFAULT_USD_RATE).suggested_price,
            (104.0 * DEFAULT_USD_RATE).round() as i64
        );
    }

    /// 实测场景（Dreams & Nightmares）：BUFF 在售 5.05 元、Steam 卖一 104 美分（精确人民币 6.94 元）。
    /// 旧口径取两侧较小价（505 分）当建议价 → 挂 Steam 白送 1.9 元/件（本机真实踩过）。
    /// 新口径必须按平台各自定价：判定卖 Steam 时建议价 = 694 分，到手 603 分。
    #[test]
    fn two_sided_prices_not_min() {
        let q = Quote {
            hashname: "Dreams & Nightmares Case".into(),
            steamsell: 104,
            steambuy: 100,
            steambuynum: 5,
            steamsellnum: 30,
            buffsell: 505,
            buffbuy: 400,
            steamsell_cny: 694,
            ..Default::default()
        };
        let d = decide(&q, 6.8);
        assert_eq!(d.direction, Direction::SellSteam);
        assert_eq!(d.steam_sell_fen, 694);
        assert_eq!(d.steam_receive_fen, 603);
        assert_eq!(d.buff_sell_fen, 505);
        assert_eq!(d.buff_receive_fen, 479);
        // 目标平台价格必须是 Steam 自己的价，不能是两侧较小值
        assert_eq!(d.target_sell_fen, 694);
        assert_eq!(d.target_receive_fen, 603);
        assert_ne!(d.target_sell_fen, d.suggested_price.min(505));
        // 成本 = max(BUFF 求购 400, Steam 买一 680) = 680 → 两侧利润率都要算得出来
        assert_eq!(d.cost, 680);
        assert!(d.sper < 0.0 && d.bper < 0.0);
    }

    /// BUFF 明显更赚时必须给 BUFF 的价，而不是 Steam 的价。
    #[test]
    fn picks_buff_price_when_buff_wins() {
        let q = Quote {
            hashname: "Cheap Sticker".into(),
            steamsell: 30,
            steambuy: 20,
            steambuynum: 5,
            steamsellnum: 9,
            buffsell: 900,
            buffbuy: 300,
            ..Default::default()
        };
        let d = decide(&q, 6.8);
        assert_eq!(d.direction, Direction::SellBuff);
        assert_eq!(d.target_sell_fen, 900);
        assert_eq!(d.target_receive_fen, 855); // ×0.95
        assert!(d.bper > d.sper);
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

    #[test]
    fn below_floor_forces_skip() {
        // 保守卖价约 750 分，底价设 1000 分 → 低于底价，强制观望。
        let mut q = base();
        q.steamsell = 150;
        q.steambuy = 120;
        q.buffsell = 800;
        q.buffbuy = 600;
        let limits = PriceLimits { floor_fen: 1000, ceiling_fen: 0 };
        let r = decide_with_limits(&q, DEFAULT_USD_RATE, limits);
        assert!(r.below_floor);
        assert_eq!(r.direction, Direction::Skip);
        assert!(!r.above_ceiling);
    }

    #[test]
    fn above_ceiling_flags_buy() {
        // 买入参考价约 600 分，上限设 500 分 → 高于上限，标记不建议买。
        let mut q = base();
        q.steamsell = 150;
        q.steambuy = 120;
        q.buffsell = 800;
        q.buffbuy = 600;
        let limits = PriceLimits { floor_fen: 0, ceiling_fen: 500 };
        let r = decide_with_limits(&q, DEFAULT_USD_RATE, limits);
        assert!(r.above_ceiling);
        assert_eq!(r.buy_price, 600);
        assert!(!r.below_floor);
    }

    #[test]
    fn zero_limits_are_unrestricted() {
        let mut q = base();
        q.steamsell = 150;
        q.steambuy = 120;
        q.buffsell = 800;
        q.buffbuy = 600;
        let r = decide_with_limits(&q, DEFAULT_USD_RATE, PriceLimits::default());
        assert!(!r.below_floor && !r.above_ceiling);
    }

    #[test]
    fn sell_adjust_no_quote_when_market_empty() {
        assert_eq!(
            plan_sell_adjust(900, 0, 0),
            SellAdjustAction::NoQuote
        );
    }

    #[test]
    fn sell_adjust_below_floor_keeps_order() {
        match plan_sell_adjust(900, 800, 1000) {
            SellAdjustAction::BelowFloor { market_fen, floor_fen } => {
                assert_eq!(market_fen, 800);
                assert_eq!(floor_fen, 1000);
            }
            other => panic!("expected BelowFloor, got {:?}", other),
        }
    }

    #[test]
    fn sell_adjust_changes_down_to_market() {
        // 当前 900，现价 800 → 降价跟到现价平。
        match plan_sell_adjust(900, 800, 0) {
            SellAdjustAction::Change { target_fen, current_fen } => {
                assert_eq!(target_fen, 800);
                assert_eq!(current_fen, 900);
            }
            other => panic!("expected Change, got {:?}", other),
        }
    }

    #[test]
    fn sell_adjust_keeps_own_lower_listing() {
        // 当前 700 已低于现价 800 → 保持，不主动提价。
        match plan_sell_adjust(700, 800, 0) {
            SellAdjustAction::KeepOwn { target_fen, current_fen } => {
                assert_eq!(target_fen, 800);
                assert_eq!(current_fen, 700);
            }
            other => panic!("expected KeepOwn, got {:?}", other),
        }
    }

    #[test]
    fn sell_adjust_same_price_no_change() {
        assert_eq!(
            plan_sell_adjust(800, 800, 0),
            SellAdjustAction::Same { target_fen: 800 }
        );
    }

    #[test]
    fn sell_adjust_at_floor_is_allowed() {
        // 现价正好等于底价 → 不低于底价，允许跟价。
        match plan_sell_adjust(900, 800, 800) {
            SellAdjustAction::Change { target_fen, .. } => assert_eq!(target_fen, 800),
            other => panic!("expected Change, got {:?}", other),
        }
    }

    #[test]
    fn buy_adjust_no_quote_when_market_empty() {
        assert_eq!(
            plan_buy_adjust(500, 0, 0),
            BuyAdjustAction::NoQuote
        );
    }

    #[test]
    fn buy_adjust_above_ceiling_skips() {
        match plan_buy_adjust(500, 600, 500) {
            BuyAdjustAction::AboveCeiling { market_fen, ceiling_fen } => {
                assert_eq!(market_fen, 600);
                assert_eq!(ceiling_fen, 500);
            }
            other => panic!("expected AboveCeiling, got {:?}", other),
        }
    }

    #[test]
    fn buy_adjust_keeps_own_higher_bid() {
        // 自己出价 700 已高于市场最高买单 600 → 保持，不抬价。
        match plan_buy_adjust(700, 600, 0) {
            BuyAdjustAction::KeepOwn { target_fen, current_fen } => {
                assert_eq!(target_fen, 600);
                assert_eq!(current_fen, 700);
            }
            other => panic!("expected KeepOwn, got {:?}", other),
        }
    }

    #[test]
    fn buy_adjust_same_price_no_change() {
        assert_eq!(
            plan_buy_adjust(600, 600, 0),
            BuyAdjustAction::Same { target_fen: 600 }
        );
    }

    #[test]
    fn buy_adjust_changes_to_market() {
        // 自己 500 低于市场最高买单 600 → 跟到现价平。
        match plan_buy_adjust(500, 600, 0) {
            BuyAdjustAction::Change { target_fen, current_fen } => {
                assert_eq!(target_fen, 600);
                assert_eq!(current_fen, 500);
            }
            other => panic!("expected Change, got {:?}", other),
        }
    }

    #[test]
    fn buy_adjust_at_ceiling_is_allowed() {
        // 现价正好等于上限 → 不高于上限，允许跟价。
        match plan_buy_adjust(500, 600, 600) {
            BuyAdjustAction::Change { target_fen, .. } => assert_eq!(target_fen, 600),
            other => panic!("expected Change, got {:?}", other),
        }
    }

    #[test]
    fn compare_buy_spread_picks_high_side() {
        // Steam 买一 100 美分 × 5.0 = 500 分；BUFF 求购 600 分 → BUFF 侧高，价差 20%。
        let q = Quote {
            hashname: "x".into(),
            steamsell: 150,
            steamsell_cny: 0,
            steambuy: 100,
            steambuynum: 4,
            steamsellnum: 2,
            buffsell: 800,
            buffbuy: 600,
            buff_sell_num: 3,
            buff_buy_num: 5,
            buyrmb: 0,
        };
        let m = compare_metrics(&q, 5.0);
        assert_eq!(m.buy_steam_rmb_fen, 500);
        assert_eq!(m.buy_best_fen, 500);
        assert_eq!(m.buy_high_side, "buff");
        assert!((m.buy_spread_pct - 20.0).abs() < 0.01);
        assert!(m.has_sell && m.has_buy);
    }

    #[test]
    fn compare_empty_when_no_quotes() {
        let q = Quote::default();
        let m = compare_metrics(&q, 5.0);
        assert!(!m.has_sell && !m.has_buy);
        assert_eq!(m.buy_high_side, "");
    }
}
