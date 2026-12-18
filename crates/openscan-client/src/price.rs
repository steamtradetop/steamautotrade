//! 全量价格快照首拉（开源客户端，本地打底缓存）。
//!
//! 价格快照是中心生成的公开静态产物，托管在 GitHub Release 资产（tag `price`，独立于客户端版本）：
//! - `manifest.json`：版本/日期/条数/sha256 校验值；
//! - `prices.json.gz`：现价主体，`{gameid, items:[{n=hashname, c=中文名, i=buffid, k=类型,
//!   s=Steam卖一(美分), b=Steam买一(美分), bs=BUFF在售(分), bb=BUFF求购(分), sn=在售量, bn=求购量}]}`。
//!
//! 快照只落最新现价到本地 `steam_item_basic` 缓存（打底查询用）；按天走势历史仍由本地
//! `steam_item_history` / `buff_item_history` 两张 history 表维护。下载走本机代理设置（与
//! 字典/登录/盘口扫描同一套代理解析）。
//!
//! 校验：先比对 manifest 的 sha256，相同则跳过；不同才下载 gzip，解压前再核对 sha256，
//! 条数与 manifest 不符则拒绝落库，避免错包。

use std::io::Read;
use std::time::Duration;

use flate2::read::GzDecoder;
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use serde_json::Value;

use crate::proxy::{self, ResolvedProxy};
use crate::store::{BasicEntry, BasicQuote, BasicStatus, LocalAccountStore};

const MANIFEST_URL: &str =
    "https://github.com/steamtradetop/steamautotrade/releases/download/price/manifest.json";
const PRICES_URL: &str =
    "https://github.com/steamtradetop/steamautotrade/releases/download/price/prices.json.gz";

/// 中心下发的价格快照清单（与中心 `manifest.json` 字段对齐）。
#[derive(Debug, Clone, Deserialize)]
pub struct PriceManifest {
    pub version: i64,
    pub date: String,
    pub gameid: i64,
    pub count: i64,
    pub sha256: String,
    #[serde(default)]
    pub bytes: i64,
}

/// 快照同步结果（供前端展示）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct PriceSyncOutcome {
    /// `already`=已是最新未下载；`synced`=已更新落库。
    pub state: String,
    pub version: i64,
    pub date: String,
    pub count: i64,
    pub message: String,
}

fn build_client(resolved: &ResolvedProxy) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("Steamtop-price");
    builder = match resolved {
        ResolvedProxy::Direct => builder.no_proxy(),
        ResolvedProxy::Use(url) => {
            let socks_h = url.replacen("socks5://", "socks5h://", 1);
            let proxy = reqwest::Proxy::all(&socks_h)
                .map_err(|e| format!("invalid proxy '{}': {}", url, e))?;
            builder.proxy(proxy)
        }
    };
    builder
        .build()
        .map_err(|e| format!("price snapshot HTTP client build failed: {e}"))
}

/// 解析 gzip 现价主体为本地缓存条目；缺省/非数字按 0 处理。
fn parse_items(payload: &Value, gameid: i64) -> Vec<BasicEntry> {
    let Some(arr) = payload.get("items").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for it in arr {
        let name = it.get("n").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if name.is_empty() {
            continue;
        }
        let cname = it.get("c").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let buffid = it.get("i").and_then(|v| v.as_i64()).unwrap_or(0);
        let kind = it.get("k").and_then(|v| v.as_str()).unwrap_or("").to_string();
        out.push(BasicEntry {
            hashname: name,
            gameid,
            cname,
            buffid,
            kind,
            steamsellmax: it.get("s").and_then(|v| v.as_i64()).unwrap_or(0),
            steambuymax: it.get("b").and_then(|v| v.as_i64()).unwrap_or(0),
            sellprice: it.get("bs").and_then(|v| v.as_i64()).unwrap_or(0),
            buyprice: it.get("bb").and_then(|v| v.as_i64()).unwrap_or(0),
            sellnum: it.get("sn").and_then(|v| v.as_i64()).unwrap_or(0),
            buynum: it.get("bn").and_then(|v| v.as_i64()).unwrap_or(0),
        });
    }
    out
}

/// 同步价格快照：已是最新则跳过；否则下载、校验、解压、落本地 basic 缓存。
/// `force=true` 忽略本地 sha256 比对，强制重新下载。
pub async fn sync(store: &LocalAccountStore, force: bool) -> Result<PriceSyncOutcome, String> {
    let resolved = proxy::resolve(store).await;
    let client = build_client(&resolved)?;

    // 1. 拉 manifest
    let manifest: PriceManifest = client
        .get(MANIFEST_URL)
        .send()
        .await
        .map_err(|e| format!("价格清单下载失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("价格清单解析失败: {e}"))?;

    let local_sha = store
        .get_config("basic_sha256")
        .map_err(|e| format!("读取本地价格版本失败: {e}"))?
        .unwrap_or_default();
    if !force && !local_sha.is_empty() && local_sha == manifest.sha256 {
        let status = store.basic_status().map_err(|e| e.to_string())?;
        return Ok(PriceSyncOutcome {
            state: "already".into(),
            version: manifest.version,
            date: manifest.date,
            count: status.count,
            message: "价格快照已是最新".into(),
        });
    }

    // 2. 下载 gzip 主体并校验 sha256
    let bytes = client
        .get(PRICES_URL)
        .send()
        .await
        .map_err(|e| format!("价格主体下载失败: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("价格主体读取失败: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual != manifest.sha256 {
        return Err(format!(
            "价格快照校验失败: sha256 不匹配（清单 {}, 实际 {}），已丢弃",
            manifest.sha256, actual
        ));
    }

    // 3. 解压
    let mut decoder = GzDecoder::new(&bytes[..]);
    let mut text = String::new();
    decoder
        .read_to_string(&mut text)
        .map_err(|e| format!("价格快照解压失败: {e}"))?;
    let payload: Value = serde_json::from_str(&text).map_err(|e| format!("价格 JSON 解析失败: {e}"))?;
    let gameid = payload
        .get("gameid")
        .and_then(|v| v.as_i64())
        .unwrap_or(manifest.gameid);
    let entries = parse_items(&payload, gameid);

    if entries.is_empty() {
        return Err("价格主体为空，拒绝落库".into());
    }
    if manifest.count > 0 && entries.len() as i64 != manifest.count {
        return Err(format!(
            "价格条数不符: 清单 {} 条，实际解析 {} 条，已丢弃",
            manifest.count, entries.len()
        ));
    }

    // 4. 落库到本地 basic 现价缓存
    store
        .basic_replace(&entries, manifest.version, &manifest.date, &manifest.sha256)
        .map_err(|e| format!("价格写入本地库失败: {e}"))?;

    Ok(PriceSyncOutcome {
        state: "synced".into(),
        version: manifest.version,
        date: manifest.date,
        count: entries.len() as i64,
        message: format!("价格快照已更新: {} 条", entries.len()),
    })
}

/// 本地价格快照状态（直读本地库，不发网络请求）。
pub fn status(store: &LocalAccountStore) -> Result<BasicStatus, String> {
    store.basic_status()
}

/// 按市场标准名查本地 basic 现价缓存；未收录返回 `None`（不发网络请求）。
pub fn lookup(store: &LocalAccountStore, hashname: &str) -> Result<Option<BasicQuote>, String> {
    store.basic_lookup(hashname)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_items_maps_fields() {
        let v = serde_json::json!({
            "gameid": 730,
            "items": [
                {"n": "AWP | Pit Viper (Minimal Wear)", "c": "AWP | 响尾蛇", "i": 34123, "k": "Rifle",
                 "s": 1234, "b": 1100, "bs": 15385, "bb": 14600, "sn": 86, "bn": 12},
                {"n": "Recoil Case", "c": "Recoil 武器箱", "i": 0, "s": 45, "b": 0, "bs": 620, "bb": 0}
            ]
        });
        let items = parse_items(&v, 730);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].buffid, 34123);
        assert_eq!(items[0].steamsellmax, 1234);
        assert_eq!(items[0].sellprice, 15385);
        assert_eq!(items[0].sellnum, 86);
        assert_eq!(items[1].buynum, 0);
    }

    #[test]
    fn parse_items_missing_price_is_zero() {
        let v = serde_json::json!({"gameid": 730, "items": [{"n": "AK-47 | Test"}]});
        let items = parse_items(&v, 730);
        assert_eq!(items[0].steamsellmax, 0);
        assert_eq!(items[0].sellprice, 0);
    }
}
