//! scansteam: Steam 公开市场 orderbook 扫描（开源外壳）。
//!
//! 解析与请求构造直接移植自中心侧 `scansteam/step/step3_scan_price.rs` 线上可跑版本，
//! 仅剥离了后端的代理池、队列、入库与能力框架。客户端 HTTP/代理管道沿用本地实现。
//!
//! 口径（与后端一致）：
//! - 公开接口 `GET https://steamcommunity.com/market/orderbook?q=Load&qp=[appid,"hashname"]`，
//!   不需要账号和登录态，只带锁美元的 cookie。
//! - `eCurrency` 必须 == 1（USD），否则视为币种错乱，返回错误让上层换代理重试。
//! - 返回的买/卖价已是 USD 美分，直接取值，不再 ×100。
//! - 无买价（无买单）视为无数据。

use std::time::Duration;

use reqwest::{Client, Proxy};
use serde_json::Value;

use crate::proxy::{self, ResolvedProxy};
use crate::store::LocalAccountStore;

/// 默认 app/context：CS2（原 CS:GO）。
pub const DEFAULT_APPID: i64 = 730;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Steam 价格扫描结果（单位：USD 美分）。字段名与中心侧 `SteamPriceResult` 保持一致。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct SteamPriceResult {
    /// 当前买一价格（美分）
    pub steambuy: i64,
    /// 当前卖一价格（美分）
    pub steamsell: i64,
    pub steambuy2: i64,
    pub steambuy3: i64,
    pub steamsell2: i64,
    pub steamsell3: i64,
    /// 买一数量
    pub steambuynum: i64,
    pub steambuynum2: i64,
    pub steambuynum3: i64,
    /// 卖一数量
    pub steamsellnum: i64,
    pub steamsellnum2: i64,
    pub steamsellnum3: i64,
    /// 卖单总数
    pub onsalenum: i64,
    /// 买单总数
    pub onbuynum: i64,
}

/// 构建直连/代理客户端。对齐后端 steamcommunity 链路：强制 HTTP/1.1（WAF 按 HTTP/2
/// 指纹拦截），`socks5://` 升级 `socks5h://` 走远程 DNS。
fn build_client(resolved: &ResolvedProxy) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(15))
        .danger_accept_invalid_certs(true)
        .cookie_store(false)
        .http1_only()
        .user_agent(USER_AGENT);

    builder = match resolved {
        ResolvedProxy::Direct => builder.no_proxy(),
        ResolvedProxy::Use(url) => {
            let socks_h = url.replacen("socks5://", "socks5h://", 1);
            let proxy = Proxy::all(&socks_h).map_err(|e| format!("invalid proxy '{}': {}", url, e))?;
            builder.proxy(proxy)
        }
    };

    builder
        .build()
        .map_err(|e| format!("orderbook HTTP client build failed: {e}"))
}

/// 解析新版 orderbook 响应（移植自后端 `parse_json_response`）。
///
/// 结构: `{"data":{"success":true,"data":{
///   amtMaxBuyOrder, amtMinSellOrder, eCurrency, cBuyOrders, cSellOrders,
///   rgCompactBuyOrders:[price,count,...], rgCompactSellOrders:[price,count,...]}}}`
/// 所有价格字段已是 USD 美分，直接取值不再换算。
/// `eCurrency` 必须 ==1（USD），否则价格货币错乱，返回错误。
pub fn parse_json_response(json: &Value) -> Result<SteamPriceResult, String> {
    let wrapper = json.get("data").ok_or("[无data字段]")?;
    if !wrapper
        .get("success")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Err("[orderbook返回失败]".to_string());
    }
    let d = wrapper.get("data").ok_or("[无data.data字段]")?;

    let ecur = d.get("eCurrency").and_then(|v| v.as_i64()).unwrap_or(0);
    if ecur != 1 {
        return Err(format!("[非USD口径 eCurrency={}]", ecur));
    }

    let mut result = SteamPriceResult {
        steambuy: 0,
        steamsell: 0,
        steambuy2: 0,
        steambuy3: 0,
        steamsell2: 0,
        steamsell3: 0,
        steambuynum: 0,
        steambuynum2: 0,
        steambuynum3: 0,
        steamsellnum: 0,
        steamsellnum2: 0,
        steamsellnum3: 0,
        onsalenum: 0,
        onbuynum: 0,
    };

    // 买盘档位: [price,count, price,count, ...]（美分），第一个价格以 amtMaxBuyOrder 为准
    if let Some(arr) = d.get("rgCompactBuyOrders").and_then(|v| v.as_array()) {
        result.steambuy = d.get("amtMaxBuyOrder").and_then(|v| v.as_i64()).unwrap_or(0);
        if arr.len() >= 2 {
            result.steambuynum = arr[1].as_i64().unwrap_or(0);
        }
        if arr.len() >= 4 {
            result.steambuy2 = arr[2].as_i64().unwrap_or(0);
            result.steambuynum2 = arr[3].as_i64().unwrap_or(0);
        }
        if arr.len() >= 6 {
            result.steambuy3 = arr[4].as_i64().unwrap_or(0);
            result.steambuynum3 = arr[5].as_i64().unwrap_or(0);
        }
    }
    // 卖盘档位
    result.steamsell = d.get("amtMinSellOrder").and_then(|v| v.as_i64()).unwrap_or(0);
    if let Some(arr) = d.get("rgCompactSellOrders").and_then(|v| v.as_array()) {
        if arr.len() >= 2 {
            result.steamsellnum = arr[1].as_i64().unwrap_or(0);
        }
        if arr.len() >= 4 {
            result.steamsell2 = arr[2].as_i64().unwrap_or(0);
            result.steamsellnum2 = arr[3].as_i64().unwrap_or(0);
        }
        if arr.len() >= 6 {
            result.steamsell3 = arr[4].as_i64().unwrap_or(0);
            result.steamsellnum3 = arr[5].as_i64().unwrap_or(0);
        }
    }
    result.onsalenum = d.get("cSellOrders").and_then(|v| v.as_i64()).unwrap_or(0);
    result.onbuynum = d.get("cBuyOrders").and_then(|v| v.as_i64()).unwrap_or(0);

    // 买价无效（无买单）视为无数据，换代理/跳过
    if result.steambuy <= 0 {
        return Err("[orderbook无买价]".to_string());
    }
    Ok(result)
}

/// 构造 orderbook 请求 URL。`qp=[appid,"hashname"]`，空格编码为 `+`（与线上实测一致）。
fn build_url(appid: i64, hashname: &str) -> String {
    let qp_raw = format!(r#"[{},"{}"]"#, appid, hashname);
    let qp_enc = urlencoding::encode(&qp_raw).replace("%20", "+");
    format!(
        "https://steamcommunity.com/market/orderbook?q=Load&qp={}",
        qp_enc
    )
}

/// 查询结果附带本次实际使用的代理（与登录共用同一套代理解析），便于排查"有没有走代理"。
#[derive(Debug, Clone, serde::Serialize)]
pub struct LookupOutcome {
    #[serde(flatten)]
    pub quote: SteamPriceResult,
    /// `direct` 或 `proxy://host:port`（不含账号密码）。
    pub proxy_used: String,
}

/// 截断响应体片段，避免错误信息把整页 HTML/JSON 带出来。
fn truncate(body: &str, max: usize) -> String {
    let trimmed = body.trim();
    if trimmed.len() <= max {
        trimmed.to_string()
    } else {
        format!("{}…", &trimmed[..max])
    }
}

/// 单品查询默认重试次数：网络错误、非 USD 口径、无买价都可重试，对齐后端 Step3 的换代理重试。
const SINGLE_ATTEMPTS: u32 = 5;
/// 批量估价每件的重试次数：批量数量多，快速失败以暴露代理/币种问题。
const BULK_ATTEMPTS: u32 = 2;

/// 拉取单个物品的 Steam 公开盘口（单品查询默认重试 5 次）。
pub async fn lookup(
    store: &LocalAccountStore,
    hashname: &str,
    appid: i64,
) -> Result<LookupOutcome, String> {
    lookup_with(store, hashname, appid, SINGLE_ATTEMPTS).await
}

/// 批量估价使用：每件物品只重试 `BULK_ATTEMPTS` 次，避免长时间挂起。
pub async fn lookup_bulk(
    store: &LocalAccountStore,
    hashname: &str,
    appid: i64,
) -> Result<LookupOutcome, String> {
    lookup_with(store, hashname, appid, BULK_ATTEMPTS).await
}

/// 拉取单个物品的 Steam 公开盘口。代理解析与登录共用 `proxy::resolve`；
/// 按 `attempts` 重试（网络错误、非 USD 口径、无买价都可重试）。
pub async fn lookup_with(
    store: &LocalAccountStore,
    hashname: &str,
    appid: i64,
    attempts: u32,
) -> Result<LookupOutcome, String> {
    let hash = hashname.trim().to_string();
    if hash.is_empty() {
        return Err("[hashname为空]".to_string());
    }

    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = build_client(&resolved)?;
    let url = build_url(appid, &hash);

    let mut last_err = String::new();
    for attempt in 1..=attempts {
        let resp = client
            .get(&url)
            .header("Accept", "*/*")
            .header("Accept-Language", "zh-CN,zh;q=0.9")
            .header("Cookie", "wants_currency=USD; steamCountry=US")
            .header("x-valve-request-type", "queryAction")
            .send()
            .await;

        match resp {
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                let body: Value = match serde_json::from_str::<Value>(&text) {
                    Ok(v) => v,
                    Err(e) => {
                        last_err = format!(
                            "orderbook 非 JSON 响应 (HTTP {}, 代理 {}): {}; 片段: {}",
                            status,
                            proxy_label,
                            e,
                            truncate(&text, 200)
                        );
                        continue;
                    }
                };
                match parse_json_response(&body) {
                    Ok(quote) => {
                        return Ok(LookupOutcome {
                            quote,
                            proxy_used: proxy_label,
                        });
                    }
                    Err(diag) => {
                        last_err = format!(
                            "{} (HTTP {}, 代理 {}); 片段: {}",
                            diag,
                            status,
                            proxy_label,
                            truncate(&text, 200)
                        );
                    }
                }
            }
            Err(e) => {
                last_err = format!("Steam orderbook 请求失败 (代理 {}): {e}", proxy_label);
            }
        }

        if attempt < 5 {
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
    }

    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_parse_orderbook_usd() {
        // 线上实测样本: SSG 08 | Blue Spruce (Factory New)
        let resp = json!({"data":{"success":true,"data":{
            "amtMaxBuyOrder":66,"amtMinSellOrder":71,"eCurrency":1,
            "cBuyOrders":2319,"cSellOrders":1623,
            "rgCompactBuyOrders":[66,2,62,2,60,14],
            "rgCompactSellOrders":[71,4,72,2,74,3]
        }}});
        let r = parse_json_response(&resp).unwrap();
        assert_eq!(r.steambuy, 66); // 买一 0.66 美元 = 66 美分（直接取值，不 ×100）
        assert_eq!(r.steambuynum, 2);
        assert_eq!(r.steambuy2, 62);
        assert_eq!(r.steambuynum2, 2);
        assert_eq!(r.steambuy3, 60);
        assert_eq!(r.steambuynum3, 14);
        assert_eq!(r.steamsell, 71);
        assert_eq!(r.steamsellnum, 4);
        assert_eq!(r.onbuynum, 2319);
        assert_eq!(r.onsalenum, 1623);
    }

    #[test]
    fn test_reject_non_usd_currency() {
        // 裸请求货币跟随代理 IP：eCurrency=30，价格完全错乱 → 必须拒绝
        let resp = json!({"data":{"success":true,"data":{
            "amtMaxBuyOrder":2300,"amtMinSellOrder":2400,"eCurrency":30,
            "cBuyOrders":1,"cSellOrders":1,
            "rgCompactBuyOrders":[2300,1],"rgCompactSellOrders":[2400,1]
        }}});
        assert!(parse_json_response(&resp).is_err());
    }

    #[test]
    fn test_reject_no_buy_price() {
        let resp = json!({"data":{"success":true,"data":{
            "amtMaxBuyOrder":0,"amtMinSellOrder":71,"eCurrency":1,
            "rgCompactBuyOrders":[],"rgCompactSellOrders":[71,4]
        }}});
        assert!(parse_json_response(&resp).is_err());
    }
}
