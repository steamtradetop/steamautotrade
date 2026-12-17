//! SteamDT 开放平台行情查询（本地客户端）。
//!
//! 参考实现：`pro_steam/crates/steam/src/dataservice/steamdt.rs`、
//! `pro_steam/crates/steam/src/buffscan/steamdt_price.rs`。
//!
//! 数据源是 SteamDT 开放平台（聚合的第三方行情）；本客户端**不直连** buff.163.com。
//!
//! ## 单位口径（锁死，不能改）
//! - BUFF `sellPrice` / `biddingPrice`：人民币元 → ×100 = 人民币分。
//! - STEAM `sellPrice`：人民币元，本模块保留原值；库存在售价回填以 BUFF 口径为准。
//! - STEAM `biddingPrice` 实测恒为 0，不读取。
//!
//! ## Key 来源优先级
//! 本地配置（通用设置里填写，只存本机）> 环境变量 `STEAMDT_API_KEY` > 空（查询禁用）。
//! 开源客户端不内置运营方共享 Key，Key 不上传。

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use reqwest::Client;
use serde_json::Value;

use crate::store::LocalAccountStore;

/// 本地 SQLite 配置键：SteamDT 行情 Key。
pub const KEY_CONFIG_KEY: &str = "steamdt_key";

const SINGLE_URL: &str = "https://open.steamdt.com/open/cs2/v1/price/single";
/// 单品接口 60 次/分钟，留余量取 1.1 秒全局最小间隔。
const MIN_INTERVAL_MS: i64 = 1100;
static LAST_CALL_MS: AtomicI64 = AtomicI64::new(0);

/// Key 来源：本地保存 / 环境变量 / 未配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Saved,
    Env,
    None,
}

impl KeySource {
    pub fn as_str(self) -> &'static str {
        match self {
            KeySource::Saved => "saved",
            KeySource::Env => "env",
            KeySource::None => "none",
        }
    }
}

/// 给前端的 Key 状态：只回显是否已配置与长度，绝不回显原值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyView {
    pub has_key: bool,
    pub key_len: usize,
    pub source: KeySource,
}

/// 解析已配置的 Key：本地保存优先，其次环境变量；都没有则返回空串。
pub fn resolve_key(store: &LocalAccountStore) -> (String, KeySource) {
    if let Ok(Some(saved)) = store.get_config(KEY_CONFIG_KEY) {
        let v = saved.trim().to_string();
        if !v.is_empty() {
            return (v, KeySource::Saved);
        }
    }
    match std::env::var("STEAMDT_API_KEY") {
        Ok(k) if !k.trim().is_empty() => (k.trim().to_string(), KeySource::Env),
        _ => (String::new(), KeySource::None),
    }
}

/// 前端可见的 Key 状态（不含原值）。
pub fn key_view(store: &LocalAccountStore) -> KeyView {
    let (key, source) = resolve_key(store);
    KeyView {
        has_key: !key.is_empty(),
        key_len: key.len(),
        source,
    }
}

/// 单品报价（BUFF 金额为人民币分；STEAM 在售保留人民币元）。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct PriceQuote {
    pub market_hash_name: String,
    pub buff_sell_fen: i64,
    pub buff_buy_fen: i64,
    pub steam_sell_yuan: f64,
    pub buff_update_time: i64,
    pub steam_update_time: i64,
}

/// 人民币元 → 人民币分（四舍五入）。
pub fn yuan_to_fen(yuan: f64) -> i64 {
    if yuan <= 0.0 {
        return 0;
    }
    (yuan * 100.0).round() as i64
}

/// 解析单品接口返回的 `data` 数组（平台名大小写不敏感）。
/// 只取 BUFF / STEAM；其余僵尸平台与恒 0 的 STEAM 求购价忽略。
/// 两个有效在售价都为 0 时返回 `None`（表示无有效行情）。
pub fn parse_price(hashname: &str, body: &Value) -> Option<PriceQuote> {
    let arr = body.get("data")?.as_array()?;
    let mut out = PriceQuote {
        market_hash_name: hashname.to_string(),
        ..Default::default()
    };
    for p in arr {
        let platform = p
            .get("platform")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_uppercase();
        let sell = p.get("sellPrice").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let buy = p.get("biddingPrice").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let ts = p.get("updateTime").and_then(|v| v.as_i64()).unwrap_or(0);
        match platform.as_str() {
            "BUFF" => {
                out.buff_sell_fen = yuan_to_fen(sell);
                out.buff_buy_fen = yuan_to_fen(buy);
                out.buff_update_time = ts;
            }
            "STEAM" => {
                out.steam_sell_yuan = sell.max(0.0);
                out.steam_update_time = ts;
            }
            _ => {}
        }
    }
    if out.buff_sell_fen <= 0 && out.steam_sell_yuan <= 0.0 {
        return None;
    }
    Some(out)
}

/// SteamDT 客户端（直连，绕过本机代理；与后端采集服务一致）。
pub struct SteamDtClient {
    key: String,
    client: Client,
}

impl SteamDtClient {
    pub fn new(key: &str) -> Result<Self, String> {
        if key.trim().is_empty() {
            return Err("尚未配置 SteamDT 行情 Key".to_string());
        }
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| format!("行情 HTTP 客户端构建失败: {e}"))?;
        Ok(Self {
            key: key.to_string(),
            client,
        })
    }

    /// 全局节流：距上次调用不足 1.1 秒则补齐等待。
    async fn throttle() {
        let now = chrono::Utc::now().timestamp_millis();
        let last = LAST_CALL_MS.load(Ordering::Relaxed);
        let wait = MIN_INTERVAL_MS - (now - last);
        if wait > 0 {
            tokio::time::sleep(Duration::from_millis(wait as u64)).await;
        }
        LAST_CALL_MS.store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
    }

    /// 查单品行情；返回 `None` 表示该物品无有效行情（调用方展示「-」）。
    pub async fn lookup(&self, hashname: &str) -> Result<Option<PriceQuote>, String> {
        if hashname.trim().is_empty() {
            return Err("物品名称为空".to_string());
        }
        Self::throttle().await;
        let resp = self
            .client
            .get(SINGLE_URL)
            .query(&[("marketHashName", hashname)])
            .header("Authorization", format!("Bearer {}", self.key))
            .send()
            .await
            .map_err(|e| format!("SteamDT 请求失败: {e}"))?;

        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("SteamDT 响应解析失败(status={status}): {e}"))?;

        if !body
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let msg = body
                .get("errorMsg")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let code = body
                .get("errorCode")
                .or_else(|| body.get("code"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            return Err(format!("SteamDT 返回失败: {msg} (code={code})"));
        }
        Ok(parse_price(hashname, &body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_yuan_to_fen() {
        assert_eq!(yuan_to_fen(249.48), 24948);
        assert_eq!(yuan_to_fen(1.87), 187);
        assert_eq!(yuan_to_fen(0.0), 0);
        assert_eq!(yuan_to_fen(-3.0), 0);
    }

    #[test]
    fn test_parse_price() {
        let v: Value = serde_json::json!({
            "success": true,
            "data": [
                {"platform":"BUFF","sellPrice":249.48,"biddingPrice":191.0,"updateTime":1765780000},
                {"platform":"STEAM","sellPrice":313.03,"biddingPrice":0.0,"updateTime":1765780001}
            ]
        });
        let q = parse_price("★ Driver Gloves | Overtake (Battle-Scarred)", &v).unwrap();
        assert_eq!(q.buff_sell_fen, 24948);
        assert_eq!(q.buff_buy_fen, 19100);
        assert_eq!(q.steam_sell_yuan, 313.03);
        assert_eq!(q.buff_update_time, 1765780000);
    }

    #[test]
    fn test_parse_price_ignores_zombies_and_zero() {
        let v: Value = serde_json::json!({
            "success": true,
            "data": [
                {"platform":"WAXPEER","sellPrice":0,"biddingPrice":0,"updateTime":1756742400},
                {"platform":"BUFF","sellPrice":6.87,"biddingPrice":6.4,"updateTime":1797492652},
                {"platform":"STEAM","sellPrice":0.0,"biddingPrice":0.0,"updateTime":0}
            ]
        });
        let q = parse_price("AWP | Pit Viper (Minimal Wear)", &v).unwrap();
        assert_eq!(q.buff_sell_fen, 687);
        assert_eq!(q.buff_buy_fen, 640);
        assert_eq!(q.steam_sell_yuan, 0.0);
    }

    #[test]
    fn test_parse_price_empty_is_none() {
        let v: Value = serde_json::json!({"success": true, "data": []});
        assert!(parse_price("x", &v).is_none());
        let v2: Value = serde_json::json!({"success": true, "data": [
            {"platform":"STEAM","sellPrice":0.0,"biddingPrice":0.0}
        ]});
        assert!(parse_price("x", &v2).is_none());
    }
}
