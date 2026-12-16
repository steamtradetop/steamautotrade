//! protocol：对外 JSON / 对内 Protobuf 的 schema 与 trait 契约。
//! 这是公私边界——私有仓 openscan-core 的算法库实现这里的 trait，
//! 公开客户端只依赖 trait，看不到私有实现。

use serde::{Deserialize, Serialize};

/// 采集项（客户端上传 / 中心入库）。金额单位=分。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanItem {
    pub hashname: String,
    /// BUFF  sell 价（分）
    pub buff_sell_fen: i64,
    /// BUFF  buy 价（分）
    pub buff_buy_fen: i64,
    /// Steam 买价（美分）
    pub steam_buy_usd_fen: i64,
    /// Steam 卖价（美分）
    pub steam_sell_usd_fen: i64,
    pub source: String,
    pub ts: i64,
}

/// 策略决策输出（中心算法 → 客户端执行）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decision {
    pub hashname: String,
    /// 方向：buy / sell / hold
    pub action: String,
    /// 建议价（分）
    pub price_fen: i64,
    /// 分层 L4/L5/L6
    pub tier: String,
    pub reason: String,
}

/// 私有算法库需实现的契约（buysell-core / data-filter / pricing-engine）。
/// 公开仓只有 trait 定义，具体实现在私有仓，以二进制制品链接。
pub trait ProfitEngine: Send + Sync {
    /// 给定采集项与配置，输出策略决策
    fn decide(&self, item: &ScanItem) -> Option<Decision>;
    fn name(&self) -> &str;
}

/// 数据过滤契约（私有实现）
pub trait DataFilter: Send + Sync {
    /// 交叉验证 + 可信度打分，脏数据返回 None
    fn validate(&self, items: &[ScanItem]) -> Vec<ScanItem>;
}
