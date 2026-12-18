//! 本地饰品字典同步（开源客户端）。
//!
//! 字典是中心生成的公开静态快照，托管在 GitHub Release 资产（tag `dict`，独立于客户端版本）：
//! - `manifest.json`：版本/日期/条数/sha256 校验值；
//! - `items.json.gz`：字典主体，`{gameid, items:[{n=marketHashName, c=中文名, b=buffid}]}`。
//!
//! 客户端不持任何第三方行情 Key；下载走本机代理设置（与登录/盘口扫描同一套代理解析）。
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
use crate::store::{DictEntry, LocalAccountStore};

const MANIFEST_URL: &str =
    "https://github.com/steamtradetop/steamautotrade/releases/download/dict/manifest.json";
const ITEMS_URL: &str =
    "https://github.com/steamtradetop/steamautotrade/releases/download/dict/items.json.gz";

/// 中心下发的字典清单（与中心 `manifest.json` 字段对齐）。
#[derive(Debug, Clone, Deserialize)]
pub struct DictManifest {
    pub version: i64,
    pub date: String,
    pub gameid: i64,
    pub count: i64,
    #[serde(default)]
    pub buff_count: i64,
    pub sha256: String,
    #[serde(default)]
    pub bytes: i64,
}

/// 同步结果（供前端展示）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DictSyncOutcome {
    /// `already`=已是最新未下载；`synced`=已更新落库。
    pub state: String,
    pub version: i64,
    pub date: String,
    pub count: i64,
    pub buff_count: i64,
    pub message: String,
}

fn build_client(resolved: &ResolvedProxy) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("Steamtop-dict");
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
        .map_err(|e| format!("dict HTTP client build failed: {e}"))
}

/// 解析 gzip 字典主体为本地条目；`b` 缺省/非数字按 0 处理。
fn parse_items(payload: &Value, gameid: i64) -> Vec<DictEntry> {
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
        let buffid = it
            .get("b")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        out.push(DictEntry {
            market_hash_name: name,
            cname,
            buffid,
            gameid,
            kind: String::new(),
        });
    }
    out
}

/// 同步字典：已是最新则跳过；否则下载、校验、解压、落库。
/// `force=true` 忽略本地 sha256 比对，强制重新下载。
pub async fn sync(store: &LocalAccountStore, force: bool) -> Result<DictSyncOutcome, String> {
    let resolved = proxy::resolve(store).await;
    let client = build_client(&resolved)?;

    // 1. 拉 manifest
    let manifest: DictManifest = client
        .get(MANIFEST_URL)
        .send()
        .await
        .map_err(|e| format!("字典清单下载失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("字典清单解析失败: {e}"))?;

    let local_sha = store
        .get_config("dict_sha256")
        .map_err(|e| format!("读取本地字典版本失败: {e}"))?
        .unwrap_or_default();
    if !force && !local_sha.is_empty() && local_sha == manifest.sha256 {
        let status = store.dict_status().map_err(|e| e.to_string())?;
        return Ok(DictSyncOutcome {
            state: "already".into(),
            version: manifest.version,
            date: manifest.date,
            count: status.count,
            buff_count: status.buff_count,
            message: "字典已是最新".into(),
        });
    }

    // 2. 下载 gzip 主体并校验 sha256
    let bytes = client
        .get(ITEMS_URL)
        .send()
        .await
        .map_err(|e| format!("字典主体下载失败: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("字典主体读取失败: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual != manifest.sha256 {
        return Err(format!(
            "字典校验失败: sha256 不匹配（清单 {}, 实际 {}），已丢弃",
            manifest.sha256, actual
        ));
    }

    // 3. 解压
    let mut decoder = GzDecoder::new(&bytes[..]);
    let mut text = String::new();
    decoder
        .read_to_string(&mut text)
        .map_err(|e| format!("字典解压失败: {e}"))?;
    let payload: Value = serde_json::from_str(&text).map_err(|e| format!("字典 JSON 解析失败: {e}"))?;
    let gameid = payload
        .get("gameid")
        .and_then(|v| v.as_i64())
        .unwrap_or(manifest.gameid);
    let entries = parse_items(&payload, gameid);

    if entries.is_empty() {
        return Err("字典主体为空，拒绝落库".into());
    }
    if manifest.count > 0 && entries.len() as i64 != manifest.count {
        return Err(format!(
            "字典条数不符: 清单 {} 条，实际解析 {} 条，已丢弃",
            manifest.count,
            entries.len()
        ));
    }

    // 4. 落库
    let buff_count = entries.iter().filter(|e| e.buffid > 0).count() as i64;
    store
        .dict_replace(&entries, manifest.version, &manifest.date, &manifest.sha256)
        .map_err(|e| format!("字典写入本地库失败: {e}"))?;

    Ok(DictSyncOutcome {
        state: "synced".into(),
        version: manifest.version,
        date: manifest.date,
        count: entries.len() as i64,
        buff_count,
        message: format!("字典已更新: {} 条（含 BUFF 映射 {} 条）", entries.len(), buff_count),
    })
}

/// 本地字典状态（直读本地库，不发网络请求）。
pub fn status(store: &LocalAccountStore) -> Result<crate::store::DictStatus, String> {
    store.dict_status()
}

/// 按市场标准名查 BUFF 商品 id；无映射返回 `None`。
pub fn lookup_buffid(store: &LocalAccountStore, hashname: &str) -> Result<Option<i64>, String> {
    Ok(store.dict_lookup(hashname)?.map(|e| e.buffid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_items_maps_fields() {
        let v = serde_json::json!({
            "gameid": 730,
            "items": [
                {"n": "AWP | Pit Viper (Minimal Wear)", "c": "AWP | 响尾蛇 (略有磨损)", "b": 34123},
                {"n": "Recoil Case", "c": "Recoil 武器箱", "b": 0},
                {"n": "", "c": "空名应跳过", "b": 1}
            ]
        });
        let items = parse_items(&v, 730);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].buffid, 34123);
        assert_eq!(items[0].gameid, 730);
        assert_eq!(items[1].buffid, 0);
    }

    #[test]
    fn parse_items_missing_buffid_is_zero() {
        let v = serde_json::json!({"gameid": 730, "items": [{"n": "AK-47 | Test", "c": "测试"}]});
        let items = parse_items(&v, 730);
        assert_eq!(items[0].buffid, 0);
    }
}
