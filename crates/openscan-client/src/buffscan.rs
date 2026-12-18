//! buffscan: BUFF 公开商品 info 查询（开源外壳，无 Cookie）。
//!
//! 公开接口 `GET https://buff.163.com/api/market/goods/info?game=csgo&goods_id=<buffid>`，
//! 不需要账号 Cookie；按本地字典里的 BUFF 商品编号查询在售最低价 / 求购最高价与挂单量。
//! 代理复用 `proxy::resolve`（与登录、Steam 盘口扫描同一套代理解析）。
//!
//! 价格单位：人民币分（接口返回的元字符串 ×100）。
//! 按名称搜编号的搜索接口需要 Cookie，客户端不调用；编号一律来自本地字典。

use std::time::Duration;

use reqwest::{Client, Proxy};
use serde_json::Value;

use crate::dict;
use crate::proxy::{self, ResolvedProxy};
use crate::store::LocalAccountStore;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// BUFF 商品行情（人民币分）。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct BuffQuote {
    /// BUFF 商品编号（来自本地字典）。
    pub buffid: i64,
    #[serde(rename = "marketHashName")]
    pub market_hash_name: String,
    /// BUFF 中文名。
    pub cname: String,
    /// 在售最低价（人民币分）；0 = 暂无在售挂单。
    pub sellprice_fen: i64,
    /// 在售挂单数量。
    pub sellnum: i64,
    /// 求购最高价（人民币分）；0 = 暂无求购单。
    pub buyprice_fen: i64,
    /// 求购挂单数量。
    pub buynum: i64,
    /// BUFF 侧展示的 Steam 参考价（人民币分，预留展示）。
    pub steam_price_cny_fen: i64,
    /// 物品类型（BUFF `tags.type.internal_name`，首版预留）。
    pub kind: String,
    /// `direct` 或 `proxy://host:port`（不含账号密码）。
    pub proxy_used: String,
}

/// appid → BUFF 游戏标识（与中心侧 `gameid_to_buff_game` 对齐）。
fn game_to_buff(gameid: i64) -> &'static str {
    match gameid {
        440 => "tf2",
        570 => "dota2",
        753 => "steam",
        _ => "csgo",
    }
}

/// 接口价格为人民币元字符串（可能含千分位逗号），统一换算成人民币分。
fn price_to_fen(s: &str) -> i64 {
    let t = s.replace(",", "").trim().to_string();
    if t.is_empty() || t == "0" {
        return 0;
    }
    t.parse::<f64>().map(|v| (v * 100.0) as i64).unwrap_or(0)
}

/// 构建直连/代理客户端。与 scansteam 同一套：强制 HTTP/1.1，`socks5://` 升级 `socks5h://`。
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
        .map_err(|e| format!("BUFF info HTTP client build failed: {e}"))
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

/// 解析公开 info 响应。口径移植自中心侧 `scan_public_api`。
fn parse_info(json: &Value, buffid: i64) -> Result<BuffQuote, String> {
    let code = json["code"].as_str().unwrap_or("");
    if code != "OK" {
        return Err(format!(
            "BUFF 返回错误: {}",
            json.get("error").and_then(|v| v.as_str()).unwrap_or("未知错误")
        ));
    }

    let d = json.get("data").ok_or("[无 data 字段]")?;
    let hashname = d["market_hash_name"].as_str().unwrap_or("");
    if hashname.is_empty() {
        return Err("未找到该商品信息".to_string());
    }

    let goods_info = d.get("goods_info");
    let kind = goods_info
        .and_then(|g| g.get("info"))
        .and_then(|i| i.get("tags"))
        .and_then(|t| t.get("type"))
        .and_then(|t| t.get("internal_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Ok(BuffQuote {
        buffid,
        market_hash_name: hashname.to_string(),
        cname: d["name"].as_str().unwrap_or("").to_string(),
        sellprice_fen: price_to_fen(d["sell_min_price"].as_str().unwrap_or("0")),
        sellnum: d["sell_num"].as_i64().unwrap_or(0),
        buyprice_fen: price_to_fen(d["buy_max_price"].as_str().unwrap_or("0")),
        buynum: d["buy_num"].as_i64().unwrap_or(0),
        steam_price_cny_fen: price_to_fen(
            goods_info
                .and_then(|g| g["steam_price_cny"].as_str())
                .unwrap_or("0"),
        ),
        kind,
        proxy_used: String::new(),
    })
}

/// 按 BUFF 商品编号查询公开 info。单次请求，不做重试循环（公开接口也保持保守）。
pub async fn lookup(
    store: &LocalAccountStore,
    buffid: i64,
    gameid: i64,
) -> Result<BuffQuote, String> {
    if buffid <= 0 {
        return Err("buffid 无效".to_string());
    }

    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = build_client(&resolved)?;
    let game = game_to_buff(gameid);
    let url = format!(
        "https://buff.163.com/api/market/goods/info?game={}&goods_id={}",
        game, buffid
    );

    let resp = client
        .get(&url)
        .header("Accept", "*/*")
        .header("Accept-Language", "zh-CN,zh;q=0.9")
        .send()
        .await
        .map_err(|e| format!("BUFF info 请求失败 (代理 {}): {e}", proxy_label))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str::<Value>(&text).map_err(|e| {
        format!(
            "BUFF 非 JSON 响应 (HTTP {}, 代理 {}): {}; 片段: {}",
            status,
            proxy_label,
            e,
            truncate(&text, 200)
        )
    })?;

    let mut quote = parse_info(&body, buffid)?;
    quote.proxy_used = proxy_label;
    Ok(quote)
}

/// 按市场标准名查询：先从本地字典取 BUFF 编号，再请求公开 info。
/// 字典未收录该编号时返回明确错误，不回退到需要 Cookie 的搜索接口。
pub async fn lookup_by_name(
    store: &LocalAccountStore,
    hashname: &str,
    gameid: i64,
) -> Result<BuffQuote, String> {
    let hash = hashname.trim();
    if hash.is_empty() {
        return Err("饰品名称为空".to_string());
    }
    let buffid = dict::lookup_buffid(store, hash)?
        .ok_or_else(|| format!("字典未收录该饰品的 BUFF 编号: {}", hash))?;
    lookup(store, buffid, gameid).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_to_fen_handles_commas_and_zero() {
        assert_eq!(price_to_fen("1,234.56"), 123456);
        assert_eq!(price_to_fen("0"), 0);
        assert_eq!(price_to_fen(""), 0);
        assert_eq!(price_to_fen("3.5"), 350);
        assert_eq!(price_to_fen("abc"), 0);
    }

    #[test]
    fn parse_info_maps_fields() {
        let json = serde_json::json!({
            "code": "OK",
            "data": {
                "market_hash_name": "AWP | Dragon Lore (Field-Tested)",
                "name": "巨龙传说",
                "sell_min_price": "12,345.67",
                "buy_max_price": "12,000.00",
                "sell_num": 12,
                "buy_num": 3,
                "appid": 730,
                "goods_info": {
                    "steam_price_cny": "9,800.10",
                    "info": { "tags": { "type": { "internal_name": "csgo_type_weapon" } } }
                }
            }
        });
        let q = parse_info(&json, 34075).unwrap();
        assert_eq!(q.buffid, 34075);
        assert_eq!(q.market_hash_name, "AWP | Dragon Lore (Field-Tested)");
        assert_eq!(q.cname, "巨龙传说");
        assert_eq!(q.sellprice_fen, 1_234_567);
        assert_eq!(q.sellnum, 12);
        assert_eq!(q.buyprice_fen, 1_200_000);
        assert_eq!(q.buynum, 3);
        assert_eq!(q.steam_price_cny_fen, 980_010);
        assert_eq!(q.kind, "csgo_type_weapon");
    }

    #[test]
    fn parse_info_rejects_non_ok() {
        let json = serde_json::json!({"code": "Login Required", "error": "need login"});
        assert!(parse_info(&json, 1).is_err());
    }

    #[test]
    fn parse_info_requires_hashname() {
        let json = serde_json::json!({"code": "OK", "data": {"name": "无名单品"}});
        assert!(parse_info(&json, 1).is_err());
    }
}
