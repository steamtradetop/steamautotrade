//! 中心行情后端（Cloudflare Worker）公开对接。
//!
//! 只存取公开行情（价、量），**不发送、不存储任何账号 Cookie**。中心地址存本地
//! `app_config`：留空即不连中心，纯本地扫描；未配置时回退到内置公开中心地址。
//!
//! 上报字段对齐中心 `steam_item_basic`：Steam 侧美分、BUFF 侧人民币分；0 值表示本次
//! 未取到，由中心保留旧值，不在此用 0 冲掉已有数据。

use std::time::Duration;

use reqwest::{Client, Proxy};
use serde_json::Value;

use crate::proxy::{self, ResolvedProxy};
use crate::store::LocalAccountStore;

/// 本地配置键：中心 API 基地址（空串=显式禁用中心）。
pub const CENTER_BASE_KEY: &str = "center_api_base";

/// 内置公开中心地址。开源客户端默认连此地址；部署方可在设置里覆盖或清空。
const DEFAULT_BASE: &str = "https://openscan-api.steamtradetop.workers.dev";

const USER_AGENT: &str = "Steamtop/0.2 (openscan-client)";

/// 一条待上报的公开行情（本地估价结果）。金额单位与中心 basic 列一致：
/// Steam 价为美元美分，BUFF 价为人民币分。
#[derive(Debug, Clone)]
pub struct CenterReport {
    pub hashname: String,
    pub gameid: i64,
    /// Steam 卖一（美分）→ basic.steamsellmax
    pub steamsell: i64,
    /// Steam 买一（美分）→ basic.steambuymax
    pub steambuy: i64,
    /// BUFF 在售最低价（分）→ basic.sellprice
    pub sellprice_fen: i64,
    /// BUFF 求购最高价（分）→ basic.buyprice
    pub buffbuy_fen: i64,
    /// BUFF 在售量 → basic.sellnum
    pub buff_sell_num: i64,
    /// BUFF 求购量 → basic.buynum
    pub buff_buy_num: i64,
}

/// 读取中心基地址；显式清空（空串）返回 `None` 表示禁用中心；未配置回退内置公开地址。
pub fn center_base(store: &LocalAccountStore) -> Option<String> {
    match store.get_config(CENTER_BASE_KEY) {
        Ok(Some(raw)) => {
            let t = raw.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.trim_end_matches('/').to_string())
            }
        }
        Ok(None) => Some(DEFAULT_BASE.to_string()),
        Err(_) => Some(DEFAULT_BASE.to_string()),
    }
}

/// 中心是否启用（未显式禁用即启用）。
pub fn center_enabled(store: &LocalAccountStore) -> bool {
    center_base(store).is_some()
}

/// 构建直连/代理客户端。复用本机代理设置（与登录、Steam/BUFF 扫描同一套代理解析）；
/// 强制 HTTP/1.1，`socks5://` 升级 `socks5h://` 走远程 DNS。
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
        .map_err(|e| format!("center HTTP client build failed: {e}"))
}

/// 中心单品查询。命中返回 basic 行；中心未收录返回 `Ok(None)`；中心不可用返回 `Err`。
pub async fn lookup(store: &LocalAccountStore, hashname: &str) -> Result<Option<Value>, String> {
    let base = match center_base(store) {
        Some(b) => b,
        None => return Ok(None),
    };
    let resolved = proxy::resolve(store).await;
    let client = build_client(&resolved)?;

    let mut url = reqwest::Url::parse(&format!("{}/api/price", base))
        .map_err(|e| format!("invalid center base: {}", e))?;
    url.query_pairs_mut().append_pair("marketHashName", hashname);

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("center request failed: {}", e))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("center response parse failed: {}", e))?;

    if status.as_u16() == 404 {
        return Ok(None);
    }
    let ok = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        return Err(body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("center returned an error")
            .to_string());
    }
    Ok(body.get("item").cloned())
}

/// 批量上报结果。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct UploadOutcome {
    /// 中心未启用（纯本地）。
    pub disabled: bool,
    /// 本次实际写入中心的条目数。
    pub upserted: usize,
    /// 与现值一致被跳过的条目数。
    pub skipped: usize,
    /// 中心返回失败的条目数。
    pub failed: usize,
    /// 中心不可用时的错误信息（不阻塞本地估价流程）。
    pub error: String,
}

/// 批量上报公开行情。中心不可用或禁用时返回 `UploadOutcome`（不向上抛错，避免影响本地
/// 估价）；只传公开价量，不带任何 Cookie。
pub async fn upload(store: &LocalAccountStore, items: &[CenterReport]) -> UploadOutcome {
    let base = match center_base(store) {
        Some(b) => b,
        None => return UploadOutcome { disabled: true, ..Default::default() },
    };
    if items.is_empty() {
        return UploadOutcome::default();
    }

    let resolved = proxy::resolve(store).await;
    let client = match build_client(&resolved) {
        Ok(c) => c,
        Err(e) => return UploadOutcome { error: e, ..Default::default() },
    };

    let payload = serde_json::json!({
        "items": items
            .iter()
            .map(|r| serde_json::json!({
                "hashname": r.hashname,
                "gameid": r.gameid,
                "steamsell": r.steamsell,
                "steambuy": r.steambuy,
                "sellprice_fen": r.sellprice_fen,
                "buffbuy_fen": r.buffbuy_fen,
                "buff_sell_num": r.buff_sell_num,
                "buff_buy_num": r.buff_buy_num,
            }))
            .collect::<Vec<_>>()
    });

    match client
        .post(format!("{}/api/price/upload", base))
        .json(&payload)
        .send()
        .await
    {
        Ok(resp) => {
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            UploadOutcome {
                disabled: false,
                upserted: body.get("upserted").and_then(|v| v.as_i64()).unwrap_or(0) as usize,
                skipped: body.get("skipped").and_then(|v| v.as_i64()).unwrap_or(0) as usize,
                failed: body.get("failed").and_then(|v| v.as_i64()).unwrap_or(0) as usize,
                error: body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
            }
        }
        Err(e) => UploadOutcome {
            error: format!("center upload failed: {}", e),
            ..Default::default()
        },
    }
}
