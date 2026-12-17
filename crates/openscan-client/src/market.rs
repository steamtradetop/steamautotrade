//! Local Steam public market orderbook shell (open source).
//!
//! Mirrors the center-side `scansteam/step3_scan_price.rs` parsing, stripped of the
//! queue / proxy-pool / database workflow. Reads the community orderbook anonymously
//! — no login session, only a currency-locking cookie. Prices are locked to USD and
//! kept in US cents (see protocol `ScanItem`).
//!
//! BUFF prices are **not** fetched by the client: those come from the center later.

use std::time::Duration;

use reqwest::{Client, Proxy};
use serde_json::Value;

use crate::proxy::{self, ResolvedProxy};
use crate::store::LocalAccountStore;

/// Default app/context: CS2 (formerly CS:GO).
pub const DEFAULT_APPID: i64 = 730;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";

/// Parsed top-of-book quote from the Steam public orderbook.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct OrderbookQuote {
    pub market_hash_name: String,
    pub appid: i64,
    /// Steam lowest listing price (US cents). 0 when no listing.
    pub steam_sell_usd_fen: i64,
    /// Steam highest buy order (US cents). 0 when there are no buy orders.
    pub steam_buy_usd_fen: i64,
    /// Count at the top sell level.
    pub sell_count: i64,
    /// Count at the top buy level.
    pub buy_count: i64,
    /// Total sell orders on the book.
    pub sell_orders: i64,
    /// Total buy orders on the book.
    pub buy_orders: i64,
    /// Currency lock for the cent amounts.
    pub currency: &'static str,
}

/// Build a direct/proxied client using the same proxy rules as the inventory read.
fn build_client(resolved: &ResolvedProxy) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(15))
        .danger_accept_invalid_certs(true)
        .cookie_store(false)
        .user_agent(USER_AGENT);

    builder = match resolved {
        ResolvedProxy::Direct => builder.no_proxy(),
        ResolvedProxy::Use(url) => {
            let proxy = Proxy::all(url).map_err(|e| format!("invalid proxy '{}': {}", url, e))?;
            builder.proxy(proxy)
        }
    };

    builder
        .build()
        .map_err(|e| format!("orderbook HTTP client build failed: {e}"))
}

/// Percent-encode the `qp` JSON; spaces become `+` (matches the center scan request).
fn encode_qp(qp: &str) -> String {
    let mut out = String::with_capacity(qp.len());
    for b in qp.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Parse the orderbook JSON. Rejects a non-USD currency so a geo/Proxy mismatch
/// cannot silently produce mislabeled prices.
pub fn parse_orderbook(hashname: &str, appid: i64, body: &Value) -> Result<OrderbookQuote, String> {
    let wrapper = body.get("data").ok_or("orderbook response has no data field")?;
    if !wrapper
        .get("success")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Err("orderbook reported failure".into());
    }
    let d = wrapper.get("data").ok_or("orderbook response has no data.data")?;

    let ecur = d.get("eCurrency").and_then(|v| v.as_i64()).unwrap_or(0);
    if ecur != 1 {
        return Err(format!("non-USD currency eCurrency={ecur}"));
    }

    let mut quote = OrderbookQuote {
        market_hash_name: hashname.to_string(),
        appid,
        currency: "USD",
        ..Default::default()
    };

    quote.steam_sell_usd_fen = d.get("amtMinSellOrder").and_then(|v| v.as_i64()).unwrap_or(0);
    quote.steam_buy_usd_fen = d.get("amtMaxBuyOrder").and_then(|v| v.as_i64()).unwrap_or(0);

    if let Some(arr) = d.get("rgCompactSellOrders").and_then(|v| v.as_array()) {
        if arr.len() >= 2 {
            quote.sell_count = arr[1].as_i64().unwrap_or(0);
        }
    }
    if let Some(arr) = d.get("rgCompactBuyOrders").and_then(|v| v.as_array()) {
        if arr.len() >= 2 {
            quote.buy_count = arr[1].as_i64().unwrap_or(0);
        }
    }
    quote.sell_orders = d.get("cSellOrders").and_then(|v| v.as_i64()).unwrap_or(0);
    quote.buy_orders = d.get("cBuyOrders").and_then(|v| v.as_i64()).unwrap_or(0);

    Ok(quote)
}

/// Fetch one item's Steam orderbook anonymously.
pub async fn lookup(
    store: &LocalAccountStore,
    hashname: &str,
    appid: i64,
) -> Result<OrderbookQuote, String> {
    let hash = hashname.trim().to_string();
    if hash.is_empty() {
        return Err("item name is empty".into());
    }

    let resolved = proxy::resolve(store).await;
    let client = build_client(&resolved)?;

    let qp_raw = format!(r#"[{},"{}"]"#, appid, hash);
    let url = format!(
        "https://steamcommunity.com/market/orderbook?q=Load&qp={}",
        encode_qp(&qp_raw)
    );

    let resp = client
        .get(&url)
        .header("Accept", "*/*")
        .header("Accept-Language", "zh-CN,zh;q=0.9")
        .header("Cookie", "wants_currency=USD; steamCountry=US")
        .header("x-valve-request-type", "queryAction")
        .send()
        .await
        .map_err(|e| format!("Steam orderbook request failed: {e}"))?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("orderbook response parse failed (status={status}): {e}"))?;

    parse_orderbook(&hash, appid, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_orderbook_usd_sample() {
        // Center-side live sample: SSG 08 | Blue Spruce (Factory New).
        let resp = json!({"data":{"success":true,"data":{
            "amtMaxBuyOrder":66,"amtMinSellOrder":71,"eCurrency":1,
            "cBuyOrders":2319,"cSellOrders":1623,
            "rgCompactBuyOrders":[66,2,62,2,60,14],
            "rgCompactSellOrders":[71,4,72,2,74,3]
        }}});
        let q = parse_orderbook("SSG 08 | Blue Spruce (Factory New)", 730, &resp).unwrap();
        assert_eq!(q.steam_buy_usd_fen, 66);
        assert_eq!(q.buy_count, 2);
        assert_eq!(q.steam_sell_usd_fen, 71);
        assert_eq!(q.sell_count, 4);
        assert_eq!(q.buy_orders, 2319);
        assert_eq!(q.sell_orders, 1623);
        assert_eq!(q.currency, "USD");
    }

    #[test]
    fn parse_accepts_sell_only_without_buy_orders() {
        let resp = json!({"data":{"success":true,"data":{
            "amtMaxBuyOrder":0,"amtMinSellOrder":71,"eCurrency":1,
            "rgCompactBuyOrders":[],"rgCompactSellOrders":[71,4]
        }}});
        let q = parse_orderbook("Case", 730, &resp).unwrap();
        assert_eq!(q.steam_buy_usd_fen, 0);
        assert_eq!(q.steam_sell_usd_fen, 71);
        assert_eq!(q.sell_count, 4);
    }

    #[test]
    fn reject_non_usd_currency() {
        let resp = json!({"data":{"success":true,"data":{
            "amtMaxBuyOrder":2300,"amtMinSellOrder":2400,"eCurrency":30,
            "rgCompactBuyOrders":[2300,1],"rgCompactSellOrders":[2400,1]
        }}});
        assert!(parse_orderbook("x", 730, &resp).is_err());
    }

    #[test]
    fn encode_qp_escapes_space_and_pipes() {
        assert_eq!(
            encode_qp(r#"[730,"AWP | Pit Viper (Minimal Wear)"]"#),
            "%5B730%2C%22AWP+%7C+Pit+Viper+%28Minimal+Wear%29%22%5D"
        );
    }
}
