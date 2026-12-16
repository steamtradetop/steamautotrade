//! protocol: schema and trait contracts for external JSON / internal Protobuf.
//! This is the public/private boundary -- algorithms in the private repo implement these
//! traits; the public client only depends on the traits and cannot see private implementations.

use serde::{Deserialize, Serialize};

/// Collected item (uploaded by client / persisted centrally). Monetary unit: fen (cents).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanItem {
    pub hashname: String,
    /// BUFF sell price (fen)
    pub buff_sell_fen: i64,
    /// BUFF buy price (fen)
    pub buff_buy_fen: i64,
    /// Steam buy price (US cents)
    pub steam_buy_usd_fen: i64,
    /// Steam sell price (US cents)
    pub steam_sell_usd_fen: i64,
    pub source: String,
    pub ts: i64,
}

/// Strategy decision output (central algorithm -> client execution).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decision {
    pub hashname: String,
    /// Direction: buy / sell / hold
    pub action: String,
    /// Suggested price (fen)
    pub price_fen: i64,
    /// Tier: L4/L5/L6
    pub tier: String,
    pub reason: String,
}

/// Contract to be implemented by private algorithm crates (buysell-core / data-filter / pricing-engine).
/// The public repo only defines the traits; concrete implementations live in the private repo and are linked as binaries.
pub trait ProfitEngine: Send + Sync {
    /// Given a collected item and config, output a strategy decision.
    fn decide(&self, item: &ScanItem) -> Option<Decision>;
    fn name(&self) -> &str;
}

/// Data filtering contract (private implementation).
pub trait DataFilter: Send + Sync {
    /// Cross-validation + confidence scoring; dirty data is returned as None.
    fn validate(&self, items: &[ScanItem]) -> Vec<ScanItem>;
}
