//! bufforder: 本机 BUFF 在架在售单读取（只读前置，不发起改价 / 上架 / 求购）。
//!
//! 接口契约移植自 pro_steam `buffsellorder`：
//!   `GET https://buff.163.com/api/market/sell_order/on_sale?page_num=&page_size=500&mode=2,5&fold=0&game=csgo&appid=730`
//! 需本机已登录账号的 BUFF Cookie；代理复用 `proxy::resolve`（与登录、扫价同一套）。
//! 快照落本地表 `buff_order_selling`（表名 / 核心列名对齐 pro_steam）。
//! 金额一律人民币分（接口元字符串 ×100）。

use std::time::Duration;

use reqwest::{Client, Proxy};
use serde::Deserialize;
use serde_json::Value;

use crate::buffscan;
use crate::proxy::{self, ResolvedProxy};
use crate::store::{BuyOrderRecord, LocalAccountStore, SellOrderRecord};
use crate::strategy::{self, BuyAdjustAction, SellAdjustAction};

const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const GAME: &str = "csgo";
const APPID: i64 = 730;
const PAGE_SIZE: i64 = 500;
const MAX_PAGES: i64 = 3;
/// 改价 APP 形态兜底设备标识（取不到该号 Device-Id 时使用，与 pro_steam 兜底一致）。
const FALLBACK_DEVICE_ID: &str = "55aeef62-a9ad-4e60-9199-39579cf21385";

/// 从完整 cookie 串中提取指定字段值。
fn extract_cookie_field(cookie: &str, field_name: &str) -> Option<String> {
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some(eq_pos) = part.find('=') {
            let name = part[..eq_pos].trim();
            let value = part[eq_pos + 1..].trim();
            if name == field_name {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// APP 端请求形态：Cookie 只发 `session=xxx; game=csgo`，校验靠整套 device headers + 动态 UA。
/// 契约对齐 pro_steam `build_app_cookie_and_headers`；不带 csrf。
fn build_app_request(cookiebuff: &str) -> (String, Vec<(&'static str, String)>) {
    let session = extract_cookie_field(cookiebuff, "session").unwrap_or_default();
    let device_id = extract_cookie_field(cookiebuff, "Device-Id")
        .unwrap_or_else(|| FALLBACK_DEVICE_ID.to_string());
    let cookie = format!("session={}; game={GAME}", session);
    let ua = format!(
        "Android/3600/3.5.0.0/5b259e48a30e9f17/28/Xiaomi/MI 6/sagit/{}",
        device_id
    );
    let headers = vec![
        ("User-Agent", ua),
        ("app-version", "3600".to_string()),
        ("app-version-code", "3.5.0.0".to_string()),
        ("brand", "Xiaomi".to_string()),
        ("device-id", device_id.clone()),
        ("device-id-weak", "5b259e48a30e9f17".to_string()),
        ("manufacturer", "Xiaomi".to_string()),
        ("model", "MI 6".to_string()),
        ("system-type", "Android".to_string()),
        ("system-version", "28".to_string()),
        ("locale", "zh_CN".to_string()),
        ("locale-supported", "zh-Hans".to_string()),
    ];
    (cookie, headers)
}

/// 接口价格为人民币元字符串（可能含千分位逗号），换算成人民币分。
fn price_to_fen(s: &str) -> i64 {
    let t = s.replace(",", "").trim().to_string();
    if t.is_empty() || t == "0" {
        return 0;
    }
    t.parse::<f64>().map(|v| (v * 100.0) as i64).unwrap_or(0)
}

/// 构建直连 / 代理客户端，与 buffscan / scansteam 同一套：强制 HTTP/1.1，socks5 升级 socks5h。
fn build_client(resolved: &ResolvedProxy) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(30))
        .danger_accept_invalid_certs(true)
        .cookie_store(false)
        .http1_only()
        .user_agent(USER_AGENT);

    builder = match resolved {
        ResolvedProxy::Direct => builder.no_proxy(),
        ResolvedProxy::Use(url) => {
            let socks_h = url.replacen("socks5://", "socks5h://", 1);
            let proxy = Proxy::all(&socks_h)
                .map_err(|e| format!("invalid proxy '{}': {}", url, e))?;
            builder.proxy(proxy)
        }
    };

    builder
        .build()
        .map_err(|e| format!("BUFF 订单 HTTP client build failed: {e}"))
}

fn truncate(body: &str, max: usize) -> String {
    let trimmed = body.trim();
    if trimmed.len() <= max {
        trimmed.to_string()
    } else {
        format!("{}…", &trimmed[..max])
    }
}

/// 从单个 item 解析出本地在售单记录；名称取不到时由本地字典按 buffid 反查回填。
fn parse_item(item: &Value, store: &LocalAccountStore) -> Option<SellOrderRecord> {
    let buff_order_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
    if buff_order_id.is_empty() {
        return None;
    }

    let asset_info = item.get("asset_info");
    let assetid = asset_info
        .and_then(|a| a.get("assetid"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let buffid = item.get("goods_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let sell_price = item.get("price").and_then(|v| v.as_str()).unwrap_or("");
    let income = item.get("income").and_then(|v| v.as_str()).unwrap_or("");
    let num = item.get("num").and_then(|v| v.as_i64()).unwrap_or(1).max(1);

    // 名称候选：goods.market_hash_name / goods.name / market_hash_name。
    let goods = item.get("goods");
    let mut hashname = goods
        .and_then(|g| g.get("market_hash_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if hashname.is_empty() {
        hashname = item
            .get("market_hash_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
    }
    // 字典按 buffid 反查回填。
    if hashname.is_empty() {
        if let Some(e) = store.dict_lookup_by_buffid(buffid).ok().flatten() {
            hashname = e.market_hash_name;
        }
    }

    Some(SellOrderRecord {
        buff_order_id: buff_order_id.to_string(),
        account_id: 0,
        suser: String::new(),
        assetid,
        buffid,
        market_hash_name: hashname,
        buff_sell_price: price_to_fen(sell_price),
        buff_income: price_to_fen(income),
        num,
        uptime: String::new(),
    })
}

/// 拉取指定账号的在架在售单并整体替换本地快照，返回落库条数。
///
/// 只读前置：本函数只读取自己账号的在售单，不触发任何改价 / 上架 / 求购写操作。
pub async fn refresh_sell_orders(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<usize, String> {
    let account = store.account_view(account_id)?;
    let cookiebuff = store.buff_cookie_by_id(account_id)?;
    if cookiebuff.trim().is_empty() {
        return Err("该账号未绑定 BUFF Cookie，无法读取在售单".to_string());
    }

    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = build_client(&resolved)?;

    let mut orders: Vec<SellOrderRecord> = Vec::new();
    let mut total_count: i64 = 0;

    for page_num in 1..=MAX_PAGES {
        let url = format!(
            "https://buff.163.com/api/market/sell_order/on_sale?page_num={page_num}&page_size={PAGE_SIZE}&mode=2,5&fold=0&game={GAME}&appid={APPID}"
        );

        let resp = client
            .get(&url)
            .header("Cookie", cookiebuff.as_str())
            .header("Referer", format!("https://buff.163.com/market/sell_order/on_sale?game={GAME}"))
            .send()
            .await
            .map_err(|e| format!("BUFF 在售单请求失败 (代理 {proxy_label}): {e}"))?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let body: Value = serde_json::from_str::<Value>(&text).map_err(|e| {
            format!(
                "BUFF 在售单非 JSON 响应 (HTTP {}, 代理 {}): {}; 片段: {}",
                status,
                proxy_label,
                e,
                truncate(&text, 200)
            )
        })?;

        if body.get("code").and_then(|v| v.as_str()) != Some("OK") {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("BUFF API 返回错误")
                .to_string();
            return Err(format!("BUFF 返回错误: {msg}"));
        }

        let data = body.get("data").ok_or("[无 data 字段]")?;
        if page_num == 1 {
            total_count = data.get("total_count").and_then(|v| v.as_i64()).unwrap_or(0);
        }
        let items = data
            .get("items")
            .and_then(|i| i.as_array())
            .cloned()
            .unwrap_or_default();
        if items.is_empty() {
            break;
        }

        for item in &items {
            if let Some(mut record) = parse_item(item, store) {
                record.account_id = account_id;
                record.suser = account.suser.clone();
                orders.push(record);
            }
        }

        if total_count <= page_num * PAGE_SIZE {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    store.replace_sell_orders(account_id, &account.suser, &orders)?;
    Ok(orders.len())
}

/// 读取本地在售单；`account_id` 为 None 时返回全部。
pub fn list_sell_orders(
    store: &LocalAccountStore,
    account_id: Option<i64>,
) -> Result<Vec<SellOrderRecord>, String> {
    store.list_sell_orders(account_id)
}

/// 单件在售单的改价计划（只读计算，不发起写请求）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct SellOrderPlan {
    #[serde(flatten)]
    pub order: SellOrderRecord,
    /// BUFF 最低在售现价（人民币分；0 = 暂无现价）。
    pub market_sell_fen: i64,
    /// 判定标签：change / same / keep_own / below_floor / no_quote。
    pub action: String,
    /// 建议改到的目标价（人民币分；0 = 不改动）。
    pub target_fen: i64,
    /// 中文说明。
    pub reason: String,
}

fn action_label(action: &SellAdjustAction) -> &'static str {
    match action {
        SellAdjustAction::NoQuote => "no_quote",
        SellAdjustAction::BelowFloor { .. } => "below_floor",
        SellAdjustAction::KeepOwn { .. } => "keep_own",
        SellAdjustAction::Same { .. } => "same",
        SellAdjustAction::Change { .. } => "change",
    }
}

/// 对指定账号的在售单逐条取 BUFF 现价并出改价计划。
///
/// 只读：本函数只读取公开行情并在本地判定，不发起改价 / 上架 / 求购写请求。
/// `floor_fen` 为用户全局最低卖价（人民币分；0 = 不限）。
pub async fn plan_sell_orders(
    store: &LocalAccountStore,
    account_id: i64,
    floor_fen: i64,
) -> Result<Vec<SellOrderPlan>, String> {
    let orders = store.list_sell_orders(Some(account_id))?;
    let total = orders.len();
    let mut plans = Vec::with_capacity(total);

    for (idx, order) in orders.into_iter().enumerate() {
        // 逐条取公开现价；失败容错为无现价，不中断整批。
        let market = match buffscan::lookup(store, order.buffid, 730).await {
            Ok(q) => q.sellprice_fen,
            Err(_) => 0,
        };
        let action = strategy::plan_sell_adjust(order.buff_sell_price, market, floor_fen);

        let (target_fen, reason) = match action {
            SellAdjustAction::NoQuote => (0, "暂无 BUFF 现价数据，暂不调整".to_string()),
            SellAdjustAction::BelowFloor { market_fen, floor_fen } => (
                0,
                format!("现价{}分低于最低价{}分，避免贱卖，不卖不改", market_fen, floor_fen),
            ),
            SellAdjustAction::KeepOwn { target_fen, current_fen } => (
                0,
                format!("当前挂价{}分已不高于现价{}分，保持不动", current_fen, target_fen),
            ),
            SellAdjustAction::Same { target_fen } => {
                (0, format!("挂价{}分已与现价持平，无需改动", target_fen))
            }
            SellAdjustAction::Change { target_fen, current_fen } => {
                (target_fen, format!("当前{}分 → 跟到现价{}分", current_fen, target_fen))
            }
        };

        plans.push(SellOrderPlan {
            order,
            market_sell_fen: market,
            action: action_label(&action).to_string(),
            target_fen,
            reason,
        });

        // 节流：相邻两条公开行情请求间隔 1 秒，末条不再等待。
        if idx + 1 < total {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    Ok(plans)
}

/// 单条改价结果（回写前端展示；成功 / 失败逐条记录）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ApplyResult {
    pub buff_order_id: String,
    pub buffid: i64,
    pub target_fen: i64,
    pub ok: bool,
    pub message: String,
}

/// 对单个在售单发起改价（用户在本机一键触发；不做后台定时自动跑）。
///
/// `target_fen` 为目标挂价（人民币分）。到手 income 按 BUFF 口径
/// `floor(price×0.975×100)/100`（元），与 pro_steam 改价契约一致。
async fn change_sell_order(
    store: &LocalAccountStore,
    account_id: i64,
    order_id: &str,
    buffid: i64,
    target_fen: i64,
) -> Result<(), String> {
    let cookiebuff = store.buff_cookie_by_id(account_id)?;
    if cookiebuff.trim().is_empty() {
        return Err("该账号未绑定 BUFF Cookie".to_string());
    }
    if extract_cookie_field(&cookiebuff, "session").unwrap_or_default().is_empty() {
        return Err("BUFF Cookie 缺少 session，无法改价；请重新完成 BUFF 登录".to_string());
    }
    if order_id.is_empty() || buffid == 0 || target_fen <= 0 {
        return Err("订单号 / 商品编号 / 目标价无效".to_string());
    }

    let price_yuan = target_fen as f64 / 100.0;
    let income = ((price_yuan * 0.975 * 100.0).floor() / 100.0) as f64;
    let price_str = format!("{:.2}", price_yuan);

    let resolved = proxy::resolve(store).await;
    let client = build_client(&resolved)?;
    let (app_cookie, app_headers) = build_app_request(&cookiebuff);

    let body = serde_json::json!({
        "game": GAME,
        "sell_orders": [{
            "sell_order_id": order_id,
            "price": price_yuan,
            "income": income,
            "has_market_min_price": false,
            "goods_id": buffid,
            "origin_price": price_str,
            "desc": "",
            "cdkey_id": ""
        }]
    });

    let mut req = client
        .post("https://buff.163.com/api/market/sell_order/change")
        .header("Cookie", &app_cookie)
        .header("Content-Type", "application/json; charset=utf-8");
    for (k, v) in &app_headers {
        req = req.header(*k, v);
    }
    let resp = req
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("改价请求失败: {e}"))?;
    let text = resp.text().await.unwrap_or_default();
    if text.contains(r#""code":"OK"#) || text.contains(r#""code":200"#) {
        Ok(())
    } else {
        Err(format!("改价失败: {}", truncate(&text, 300)))
    }
}

/// 批量执行改价的单条入参（前端勾选要改的条目回传；目标价人民币分）。
#[derive(Debug, Clone, Deserialize)]
pub struct ApplyOrderInput {
    pub order_id: String,
    pub buffid: i64,
    pub target_fen: i64,
}

/// 批量执行改价：逐条节流，逐条回写结果。
///
/// 仅由前端在用户点「一键改价」时调用；后端不主动发起、不自动重跑。
pub async fn apply_sell_orders(
    store: &LocalAccountStore,
    account_id: i64,
    orders: &[ApplyOrderInput],
) -> Vec<ApplyResult> {
    let mut results = Vec::new();
    let mut first = true;
    for p in orders {
        if p.target_fen <= 0 || p.order_id.is_empty() || p.buffid == 0 {
            results.push(ApplyResult {
                buff_order_id: p.order_id.clone(),
                buffid: p.buffid,
                target_fen: p.target_fen,
                ok: false,
                message: "订单号 / 商品编号 / 目标价无效".to_string(),
            });
            continue;
        }
        if !first {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        first = false;
        let target = p.target_fen;
        let res = match change_sell_order(
            store,
            account_id,
            &p.order_id,
            p.buffid,
            target,
        )
        .await
        {
            Ok(_) => ApplyResult {
                buff_order_id: p.order_id.clone(),
                buffid: p.buffid,
                target_fen: target,
                ok: true,
                message: "改价成功".to_string(),
            },
            Err(e) => ApplyResult {
                buff_order_id: p.order_id.clone(),
                buffid: p.buffid,
                target_fen: target,
                ok: false,
                message: e,
            },
        };
        results.push(res);
    }
    results
}

/// 从单个 item 解析出本地求购单记录；名称取不到时由本地字典按 buffid 反查回填。
fn parse_buy_item(item: &Value, store: &LocalAccountStore) -> Option<BuyOrderRecord> {
    let orderid = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
    if orderid.is_empty() {
        return None;
    }

    let buffid = item.get("goods_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let myval = item.get("price").and_then(|v| v.as_str()).unwrap_or("");
    let num = item.get("num").and_then(|v| v.as_i64()).unwrap_or(1).max(1);

    // 名称候选：goods.market_hash_name / market_hash_name。
    let goods = item.get("goods");
    let mut hashname = goods
        .and_then(|g| g.get("market_hash_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if hashname.is_empty() {
        hashname = item
            .get("market_hash_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
    }
    if hashname.is_empty() {
        if let Some(e) = store.dict_lookup_by_buffid(buffid).ok().flatten() {
            hashname = e.market_hash_name;
        }
    }

    Some(BuyOrderRecord {
        orderid: orderid.to_string(),
        account_id: 0,
        suser: String::new(),
        buffid,
        market_hash_name: hashname,
        myval: price_to_fen(myval),
        num,
        uptime: String::new(),
    })
}

/// 拉取指定账号的在挂求购单并整体替换本地快照，返回落库条数。
///
/// 只读前置：本函数只读取自己账号的求购单，不触发任何上架 / 求购写操作。
/// 契约移植自 pro_steam `buffbuyorder`：
///   `GET /api/market/buy_order/wait_supply?game=csgo&appid=730&page_num=1&page_size=500`
/// 单页读取（与 pro_steam 一致，不做分页循环）。
pub async fn refresh_buy_orders(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<usize, String> {
    let account = store.account_view(account_id)?;
    let cookiebuff = store.buff_cookie_by_id(account_id)?;
    if cookiebuff.trim().is_empty() {
        return Err("该账号未绑定 BUFF Cookie，无法读取求购单".to_string());
    }

    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = build_client(&resolved)?;

    let url = format!(
        "https://buff.163.com/api/market/buy_order/wait_supply?game={GAME}&appid={APPID}&page_num=1&page_size={PAGE_SIZE}"
    );

    let resp = client
        .get(&url)
        .header("Cookie", cookiebuff.as_str())
        .header("Referer", format!("https://buff.163.com/market/buy_order/wait_supply?game={GAME}"))
        .send()
        .await
        .map_err(|e| format!("BUFF 求购单请求失败 (代理 {proxy_label}): {e}"))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str::<Value>(&text).map_err(|e| {
        format!(
            "BUFF 求购单非 JSON 响应 (HTTP {}, 代理 {}): {}; 片段: {}",
            status,
            proxy_label,
            e,
            truncate(&text, 200)
        )
    })?;

    if body.get("code").and_then(|v| v.as_str()) != Some("OK") {
        let msg = body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("BUFF API 返回错误")
            .to_string();
        return Err(format!("BUFF 返回错误: {msg}"));
    }

    let data = body.get("data").ok_or("[无 data 字段]")?;
    let items = data
        .get("items")
        .and_then(|i| i.as_array())
        .cloned()
        .unwrap_or_default();

    let mut orders: Vec<BuyOrderRecord> = Vec::new();
    for item in &items {
        if let Some(mut record) = parse_buy_item(item, store) {
            record.account_id = account_id;
            record.suser = account.suser.clone();
            orders.push(record);
        }
    }

    store.replace_buy_orders(account_id, &account.suser, &orders)?;
    Ok(orders.len())
}

/// 读取本地求购单；`account_id` 为 None 时返回全部。
pub fn list_buy_orders(
    store: &LocalAccountStore,
    account_id: Option<i64>,
) -> Result<Vec<BuyOrderRecord>, String> {
    store.list_buy_orders(account_id)
}

/// 单件求购单的跟价计划（只读计算，不发起写请求）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BuyOrderPlan {
    #[serde(flatten)]
    pub order: BuyOrderRecord,
    /// BUFF 最高求购现价（人民币分；0 = 暂无现价）。
    pub market_buy_fen: i64,
    /// 判定标签：change / same / keep_own / above_ceiling / no_quote。
    pub action: String,
    /// 建议跟到的目标价（人民币分；0 = 不改动）。
    pub target_fen: i64,
    /// 中文说明。
    pub reason: String,
}

fn buy_action_label(action: &BuyAdjustAction) -> &'static str {
    match action {
        BuyAdjustAction::NoQuote => "no_quote",
        BuyAdjustAction::AboveCeiling { .. } => "above_ceiling",
        BuyAdjustAction::KeepOwn { .. } => "keep_own",
        BuyAdjustAction::Same { .. } => "same",
        BuyAdjustAction::Change { .. } => "change",
    }
}

/// 对指定账号的求购单逐条取公开求购现价并出跟价计划。
///
/// 只读：本函数只读取公开行情并在本地判定，不发起上架 / 求购写请求。
/// `ceiling_fen` 为用户全局最高买价（人民币分；0 = 不限）。
pub async fn plan_buy_orders(
    store: &LocalAccountStore,
    account_id: i64,
    ceiling_fen: i64,
) -> Result<Vec<BuyOrderPlan>, String> {
    let orders = store.list_buy_orders(Some(account_id))?;
    let total = orders.len();
    let mut plans = Vec::with_capacity(total);

    for (idx, order) in orders.into_iter().enumerate() {
        // 逐条取公开现价；失败容错为无现价，不中断整批。
        let market = match buffscan::lookup(store, order.buffid, 730).await {
            Ok(q) => q.buyprice_fen,
            Err(_) => 0,
        };
        let action = strategy::plan_buy_adjust(order.myval, market, ceiling_fen);

        let (target_fen, reason) = match action {
            BuyAdjustAction::NoQuote => (0, "暂无 BUFF 现价数据，暂不调整".to_string()),
            BuyAdjustAction::AboveCeiling { market_fen, ceiling_fen } => (
                0,
                format!("现价{}分高于最高价{}分，避免追高，不收不改", market_fen, ceiling_fen),
            ),
            BuyAdjustAction::KeepOwn { target_fen, current_fen } => (
                0,
                format!("当前出价{}分已不低于现价{}分，保持不动", current_fen, target_fen),
            ),
            BuyAdjustAction::Same { target_fen } => {
                (0, format!("出价{}分已与现价持平，无需改动", target_fen))
            }
            BuyAdjustAction::Change { target_fen, current_fen } => {
                (target_fen, format!("当前{}分 → 跟到现价{}分", current_fen, target_fen))
            }
        };

        plans.push(BuyOrderPlan {
            order,
            market_buy_fen: market,
            action: buy_action_label(&action).to_string(),
            target_fen,
            reason,
        });

        // 节流：相邻两条公开行情请求间隔 1 秒，末条不再等待。
        if idx + 1 < total {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    Ok(plans)
}

// ---------------------------------------------------------------------------
// 买入写请求：撤旧挂新（BUFF 求购单无直接改价接口，与老工具一致：先撤旧单，
// 再 preview 校验支付方式 / 余额，最后挂新求购单）。仅由本机一键触发，
// 逐条节流、成功失败逐条回写；后端不主动发起、不做后台定时自动跑。
// ---------------------------------------------------------------------------

/// 求购价按 BUFF 价格档位向上取整（0.1 / 1 / 10 元档，依据在售价落档），
/// 与 pro_steam step15 / step20 口径一致；不做 ±0.01 微调。返回人民币元。
///
/// `target_fen` 目标求购价（分）；`buffsell_fen` 当前在售最低价（分，作档位依据，0 = 无在售价）。
fn format_buy_price_yuan(target_fen: i64, buffsell_fen: i64) -> f64 {
    let mut price = target_fen as f64 / 100.0;
    if price <= 0.0 {
        return 0.0;
    }
    if buffsell_fen > 0 {
        let buffsell_yuan = buffsell_fen as f64 / 100.0;
        let min_price_yuan = buffsell_yuan / 10.0;
        let formatted = if buffsell_yuan < 50.0 {
            ((price + 0.1) * 10.0).ceil() / 10.0
        } else if buffsell_yuan < 1000.0 {
            (price + 1.0).ceil()
        } else {
            ((price + 10.0) / 10.0).ceil() * 10.0
        };
        price = if formatted < min_price_yuan {
            ((min_price_yuan + 0.1) * 10.0).ceil() / 10.0
        } else {
            formatted
        };
    } else {
        // 无在售价参考时，按 0.1 元档向上取整兜底。
        price = ((price + 0.1) * 10.0).ceil() / 10.0;
    }
    price
}

/// 预览返回的支付方式信息。
struct PreviewOutcome {
    pay_method: i64,
    passback_params: String,
}

/// 求购预览：取 selected=true 的支付方式（兜底 enough=true 的第一个），校验余额。
/// 契约移植自 pro_steam `step15_preview`。
async fn preview_buy_order(
    client: &Client,
    cookiebuff: &str,
    steamid: &str,
    buffid: i64,
    price_yuan: f64,
    num: i64,
) -> Result<PreviewOutcome, String> {
    let (app_cookie, app_headers) = build_app_request(cookiebuff);
    let body = serde_json::json!({
        "goods_id": buffid.to_string(),
        "game": GAME,
        "price": format!("{:.1}", price_yuan),
        "num": num,
        "specific": [],
        "steamid": steamid,
    });

    let mut req = client
        .post("https://buff.163.com/api/market/buy_order/create/preview")
        .header("Cookie", &app_cookie)
        .header("Content-Type", "application/json; charset=utf-8");
    for (k, v) in &app_headers {
        req = req.header(*k, v);
    }
    let resp = req
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("求购预览请求失败: {e}"))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "求购预览非 JSON 响应 (HTTP {}, 片段: {}): {}",
            status,
            truncate(&text, 200),
            e
        )
    })?;

    if body.get("code").and_then(|v| v.as_str()) != Some("OK") {
        let msg = body
            .get("error")
            .and_then(|v| v.as_str())
            .or_else(|| body.get("msg").and_then(|v| v.as_str()))
            .unwrap_or("BUFF API 返回错误")
            .to_string();
        return Err(format!("BUFF 预览错误: {}", msg));
    }

    let data = body.get("data").ok_or("预览无 data 字段")?;
    let pay_methods = data
        .get("pay_methods")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if pay_methods.is_empty() {
        return Err("预览无可用支付方式".to_string());
    }

    let mut pay_method: Option<i64> = None;
    let mut passback = String::new();
    let mut enough = false;

    for pm in &pay_methods {
        let selected = pm.get("selected").and_then(|v| v.as_bool()).unwrap_or(false);
        let value = pm.get("value").and_then(|v| v.as_i64()).unwrap_or(0);
        let params = pm
            .get("passback_params")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let pm_enough = pm.get("enough").and_then(|v| v.as_bool()).unwrap_or(false);
        if selected {
            pay_method = Some(value);
            passback = params;
            enough = pm_enough;
        }
    }

    // 兜底：没有 selected=true 时取 enough=true 的第一个。
    if pay_method.is_none() {
        for pm in &pay_methods {
            let value = pm.get("value").and_then(|v| v.as_i64()).unwrap_or(0);
            let params = pm
                .get("passback_params")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let pm_enough = pm.get("enough").and_then(|v| v.as_bool()).unwrap_or(false);
            if pm_enough {
                pay_method = Some(value);
                passback = params;
                enough = true;
                break;
            }
        }
    }

    let pay_method = pay_method.ok_or("预览无法确定支付方式")?;
    if !enough {
        return Err("余额不足（预览 enough=false）".to_string());
    }

    Ok(PreviewOutcome {
        pay_method,
        passback_params: passback,
    })
}

/// 撤掉旧求购单。契约移植自 pro_steam `step20_cancel_order`。
async fn cancel_buy_order(
    client: &Client,
    cookiebuff: &str,
    order_id: &str,
) -> Result<(), String> {
    let (app_cookie, app_headers) = build_app_request(cookiebuff);
    let body = serde_json::json!({ "game": GAME, "buy_orders": [order_id] });

    let mut req = client
        .post("https://buff.163.com/api/market/buy_order/cancel")
        .header("Cookie", &app_cookie)
        .header("Content-Type", "application/json; charset=utf-8");
    for (k, v) in &app_headers {
        req = req.header(*k, v);
    }
    let resp = req
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("取消求购单失败: {e}"))?;

    let text = resp.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    let code_ok = body.get("code").and_then(|v| v.as_str()) == Some("OK")
        || body.get("code").and_then(|v| v.as_i64()) == Some(200);
    let has_error = body.get("error").is_some() || text.contains("\"error\"");
    if has_error || (!code_ok && !text.is_empty()) {
        let msg = body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("BUFF API 返回错误");
        return Err(format!("取消求购单失败: {}", truncate(&msg.to_string(), 200)));
    }
    Ok(())
}

/// 挂新求购单，返回新订单 id。契约移植自 pro_steam `step20_create_buy_order`。
async fn create_buy_order(
    client: &Client,
    cookiebuff: &str,
    steamid: &str,
    buffid: i64,
    price_yuan: f64,
    num: i64,
    pay_method: i64,
    passback_params: &str,
) -> Result<String, String> {
    let (app_cookie, app_headers) = build_app_request(cookiebuff);
    let mut body = serde_json::json!({
        "game": GAME,
        "goods_id": buffid.to_string(),
        "price": format!("{:.1}", price_yuan),
        "num": num,
        "allow_tradable_cooldown": false,
        "specific": [],
        "pay_method": pay_method.to_string(),
        "hide_non_epay": false,
        "steamid": steamid,
        "free_pay": false,
    });
    if !passback_params.is_empty() {
        body["passback_params"] = Value::String(passback_params.to_string());
    }

    let mut req = client
        .post("https://buff.163.com/api/market/buy_order/create")
        .header("Cookie", &app_cookie)
        .header("Content-Type", "application/json; charset=utf-8");
    for (k, v) in &app_headers {
        req = req.header(*k, v);
    }
    let resp = req
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("创建求购单失败: {e}"))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "创建求购单非 JSON 响应 (HTTP {}, 片段: {}): {}",
            status,
            truncate(&text, 200),
            e
        )
    })?;

    if body.get("code").and_then(|v| v.as_str()) != Some("OK") {
        let error_msg = body
            .get("error")
            .and_then(|v| v.as_str())
            .or_else(|| body.get("msg").and_then(|v| v.as_str()))
            .unwrap_or("BUFF API 返回错误");
        let friendly = match error_msg {
            "该支付方式暂不支持" => "BUFF 端支付方式不接受（pay_method 或账号授权有问题）",
            "需要进行身份验证" => "BUFF Cookie 失效，需要重新登录",
            "余额不足" => "BUFF 钱包余额不足",
            other => other,
        };
        return Err(format!("BUFF 创建求购单错误: {}", friendly));
    }

    let order_id = body
        .get("data")
        .and_then(|d| d.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if order_id.is_empty() {
        return Err(format!("创建成功但无订单 id: {}", truncate(&text, 200)));
    }
    Ok(order_id)
}

/// 单条撤旧挂新：先撤旧单 → 预览 → 挂新单。
///
/// `ceiling_fen` 为用户最高买价（分；0 = 不限），超上限直接拦截、不发起写请求。
/// `buffsell_fen` 为当前在售最低价（分，价格档位依据）。
async fn replant_buy_order(
    store: &LocalAccountStore,
    account_id: i64,
    old_order_id: &str,
    buffid: i64,
    num: i64,
    target_fen: i64,
    buffsell_fen: i64,
    ceiling_fen: i64,
) -> Result<(), String> {
    let account = store.account_view(account_id)?;
    let cookiebuff = store.buff_cookie_by_id(account_id)?;
    if cookiebuff.trim().is_empty() {
        return Err("该账号未绑定 BUFF Cookie".to_string());
    }
    if extract_cookie_field(&cookiebuff, "session").unwrap_or_default().is_empty() {
        return Err("BUFF Cookie 缺少 session，无法挂求购单；请重新完成 BUFF 登录".to_string());
    }
    let steamid = account.steamid.trim().to_string();
    if steamid.is_empty() {
        return Err("账号缺少 steamid，无法挂求购单".to_string());
    }
    if old_order_id.is_empty() || buffid == 0 || target_fen <= 0 {
        return Err("订单号 / 商品编号 / 目标价无效".to_string());
    }
    if ceiling_fen > 0 && target_fen > ceiling_fen {
        return Err(format!(
            "目标价{}分高于最高价{}分，避免追高，已拦截",
            target_fen, ceiling_fen
        ));
    }

    let price_yuan = format_buy_price_yuan(target_fen, buffsell_fen);
    if price_yuan <= 0.0 {
        return Err("目标价无效".to_string());
    }
    let num = num.max(1);

    let resolved = proxy::resolve(store).await;
    let client = build_client(&resolved)?;

    // 1) 撤旧单；失败则终止，不重复挂新。
    cancel_buy_order(&client, &cookiebuff, old_order_id).await?;
    // 2) 预览：支付方式 / 余额校验。
    let preview = preview_buy_order(&client, &cookiebuff, &steamid, buffid, price_yuan, num).await?;
    // 3) 挂新单。
    create_buy_order(
        &client,
        &cookiebuff,
        &steamid,
        buffid,
        price_yuan,
        num,
        preview.pay_method,
        &preview.passback_params,
    )
    .await?;

    Ok(())
}

/// 批量买入跟价的单条入参（前端勾选要跟进的条目回传；目标价人民币分）。
#[derive(Debug, Clone, Deserialize)]
pub struct ApplyBuyOrderInput {
    pub order_id: String,
    pub buffid: i64,
    pub num: i64,
    pub target_fen: i64,
}

/// 批量执行撤旧挂新：逐条节流，逐条回写结果。
///
/// 仅由前端在用户点「一键跟价」时调用；后端不主动发起、不自动重跑。
/// `ceiling_fen` 为最高买价（分；0 = 不限），作为后端兜底拦截。
pub async fn apply_buy_orders(
    store: &LocalAccountStore,
    account_id: i64,
    ceiling_fen: i64,
    orders: &[ApplyBuyOrderInput],
) -> Vec<ApplyResult> {
    let mut results = Vec::new();
    let mut first = true;

    for p in orders {
        if p.target_fen <= 0 || p.order_id.is_empty() || p.buffid == 0 {
            results.push(ApplyResult {
                buff_order_id: p.order_id.clone(),
                buffid: p.buffid,
                target_fen: p.target_fen,
                ok: false,
                message: "订单号 / 商品编号 / 目标价无效".to_string(),
            });
            continue;
        }
        if !first {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        first = false;

        // 行情在售价仅作价格档位依据；失败容错为 0，按 0.1 元档兜底。
        let buffsell = match buffscan::lookup(store, p.buffid, APPID).await {
            Ok(q) => q.sellprice_fen,
            Err(_) => 0,
        };

        let res = replant_buy_order(
            store,
            account_id,
            &p.order_id,
            p.buffid,
            p.num,
            p.target_fen,
            buffsell,
            ceiling_fen,
        )
        .await;

        match res {
            Ok(_) => results.push(ApplyResult {
                buff_order_id: p.order_id.clone(),
                buffid: p.buffid,
                target_fen: p.target_fen,
                ok: true,
                message: "撤旧挂新成功".to_string(),
            }),
            Err(e) => results.push(ApplyResult {
                buff_order_id: p.order_id.clone(),
                buffid: p.buffid,
                target_fen: p.target_fen,
                ok: false,
                message: e,
            }),
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store() -> LocalAccountStore {
        let path = std::env::temp_dir().join(format!(
            "bufforder_test_{}_{}.db",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_file(&path);
        LocalAccountStore::open(path).unwrap()
    }

    #[test]
    fn price_to_fen_handles_commas_and_zero() {
        assert_eq!(price_to_fen("1,234.56"), 123456);
        assert_eq!(price_to_fen("0"), 0);
        assert_eq!(price_to_fen(""), 0);
        assert_eq!(price_to_fen("3.5"), 350);
        assert_eq!(price_to_fen("abc"), 0);
    }

    #[test]
    fn parse_item_maps_fields() {
        let store = test_store();
        let item = serde_json::json!({
            "id": "100001",
            "goods_id": 34123,
            "num": 1,
            "price": "12.50",
            "income": "12.19",
            "asset_info": { "assetid": "9876543210" },
            "goods": { "market_hash_name": "AWP | Pit Viper (Minimal Wear)" }
        });
        let rec = parse_item(&item, &store).unwrap();
        assert_eq!(rec.buff_order_id, "100001");
        assert_eq!(rec.assetid, "9876543210");
        assert_eq!(rec.buffid, 34123);
        assert_eq!(rec.buff_sell_price, 1250);
        assert_eq!(rec.buff_income, 1219);
        assert_eq!(rec.num, 1);
        assert_eq!(rec.market_hash_name, "AWP | Pit Viper (Minimal Wear)");
    }

    #[test]
    fn parse_item_skips_missing_order_id() {
        let store = test_store();
        let item = serde_json::json!({ "goods_id": 34123, "price": "1.0" });
        assert!(parse_item(&item, &store).is_none());
    }

    #[test]
    fn parse_item_name_falls_back_to_dict_by_buffid() {
        let store = test_store();
        store
            .dict_replace(
                &[crate::store::DictEntry {
                    market_hash_name: "AK-47 | Redline (FT)".into(),
                    cname: "AK 红线".into(),
                    buffid: 222,
                    gameid: 730,
                    kind: String::new(),
                }],
                1,
                "2026-12-18",
                "sha",
            )
            .unwrap();
        let item = serde_json::json!({
            "id": "100002",
            "goods_id": 222,
            "price": "8.80",
            "income": "8.58"
        });
        let rec = parse_item(&item, &store).unwrap();
        assert_eq!(rec.market_hash_name, "AK-47 | Redline (FT)");
    }

    #[test]
    fn parse_buy_item_maps_fields() {
        let store = test_store();
        let item = serde_json::json!({
            "id": "200001",
            "goods_id": 34123,
            "num": 2,
            "price": "9.90",
            "goods": { "market_hash_name": "AWP | Pit Viper (Minimal Wear)" }
        });
        let rec = parse_buy_item(&item, &store).unwrap();
        assert_eq!(rec.orderid, "200001");
        assert_eq!(rec.buffid, 34123);
        assert_eq!(rec.myval, 990);
        assert_eq!(rec.num, 2);
        assert_eq!(rec.market_hash_name, "AWP | Pit Viper (Minimal Wear)");
    }

    #[test]
    fn parse_buy_item_skips_missing_order_id() {
        let store = test_store();
        let item = serde_json::json!({ "goods_id": 34123, "price": "1.0" });
        assert!(parse_buy_item(&item, &store).is_none());
    }

    #[test]
    fn format_buy_price_tiers_by_listing_price() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        // 低档：在售 < 50 元，按 0.1 元档。
        assert!(close(format_buy_price_yuan(990, 4000), 10.0));
        // 中档：在售 50–1000 元，按 1 元档。
        assert!(close(format_buy_price_yuan(2530, 10000), 27.0));
        // 高档：在售 ≥ 1000 元，按 10 元档。
        assert!(close(format_buy_price_yuan(35000, 120000), 360.0));
        // 无在售价参考：按 0.1 元档兜底。
        assert!(close(format_buy_price_yuan(990, 0), 10.0));
        // 非法目标价返回 0。
        assert_eq!(format_buy_price_yuan(0, 4000), 0.0);
    }
}
