//! market: Steam 社区市场侧的上架 / 撤单 / 改价（撤旧挂新）与在售单快照。
//!
//! 分工：
//!   - 协议动作（sellitem / removelisting / 在售单扫描）交给 steam-kit 的 `KitMarketClient`；
//!   - 本模块只负责取本地凭据与代理、把结果映射成快照行、以及「目标到手价」的定价决策。
//!
//! 定价口径（与私有仓「绝对底价」口径一致）：
//!   目标到手价 = max(底价, 参照价 × 系数)
//!     参照价 = 库存快照里同一市场名的 BUFF 在售最低价（人民币分）；
//!     系数来自 app_config `steam_markup_pct`，默认 100（等于参照价）；
//!     底价 = strategy_price_limit 单件覆盖，为 0 时用 app_config `default_floor_fen` 全局底价，
//!            再为 0 表示不设底线。
//!   没有参照价的饰品不参与自动改价——宁可不动，也不凭猜测定价。
//!
//! 金额铁律：一律人民币分。上架接口入参是「卖家到手价」，在售单读回的是「买家支付价」，
//! 两者按约 15% 手续费换算（Steam 5% + 游戏 10%）。

use std::collections::HashMap;

use steam_kit::market::KitMarketClient;

use crate::proxy::{self, ResolvedProxy};
use crate::session::ensure_session_id;
use crate::store::{LocalAccountStore, SteamListing, SteamMarketEvent, SteamWallet};

const APPID: i64 = 730;
/// Steam 市场手续费率（百分比，对"卖家到手价"取上限）。
///
/// 实测校准（2026-12-27，同一个号两笔真实成交）：
///   到手 13 分 → 买家付 16 分（费 3 分）
///   到手 200 分 → 买家付 205 分（费 5 分）
/// 即费用 ≈ max(3 分, 2.5%)，而不是坊间常说的 15%（那是"按买家支付价抽 15%"的旧口径，
/// 与实际不符）。这里只用于列表展示与低价拦截，真实到手以 Steam 返回 / 成交流水为准。
const FEE_PERMILLE: i64 = 25;
/// Steam 每件最低手续费（分）。
const MIN_FEE_FEN: i64 = 3;
/// 全局底价配置键（与 BUFF 侧策略共用同一个键）。
const GLOBAL_FLOOR_KEY: &str = "default_floor_fen";
/// 参照价系数（百分比）配置键；100 = 等于参照价。
const MARKUP_KEY: &str = "steam_markup_pct";
/// Steam 市场要求买家支付价不低于 3 分。
const MIN_BUYER_FEN: i64 = 3;

fn ceil_per_mille(value: i64, per_mille: i64) -> i64 {
    if value <= 0 {
        return 0;
    }
    (value * per_mille + 999) / 1000
}

/// 单件手续费（分）：`max(最低费, 按率取整)`。
fn fee_of(receive_fen: i64) -> i64 {
    ceil_per_mille(receive_fen, FEE_PERMILLE).max(MIN_FEE_FEN)
}

/// 买家支付价 → 卖家到手价（估算）。
pub fn receive_from_buyer(buyer_fen: i64) -> i64 {
    if buyer_fen <= 0 {
        return 0;
    }
    // 反解：从到手价 r 出发，存在 fee(r) 使 r + fee(r) == buyer，二分取最大满足者。
    let mut lo = 0;
    let mut hi = buyer_fen;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if mid + fee_of(mid) <= buyer_fen {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// 卖家到手价 → 买家支付价（估算）。
pub fn buyer_from_receive(receive_fen: i64) -> i64 {
    if receive_fen <= 0 {
        return 0;
    }
    receive_fen + fee_of(receive_fen)
}

/// 单件改价的决策结果：`action` 为 no_quote / same / change。
pub fn decide_target(
    current_receive_fen: i64,
    quote_fen: i64,
    floor_fen: i64,
    markup_pct: i64,
) -> (i64, &'static str) {
    if quote_fen <= 0 {
        return (0, "no_quote");
    }
    let markup = if markup_pct <= 0 { 100 } else { markup_pct };
    let mut target = (quote_fen * markup + 50) / 100;
    if floor_fen > 0 && target < floor_fen {
        target = floor_fen;
    }
    if target == current_receive_fen {
        (target, "same")
    } else {
        (target, "change")
    }
}

/// 一条改价计划（只读计算，不发起写请求）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct RepricePlan {
    pub listingid: String,
    pub assetid: String,
    pub market_hash_name: String,
    /// 当前买家支付价（分）。
    pub current_price_fen: i64,
    /// 当前到手价（分）。
    pub current_receive_fen: i64,
    /// 目标到手价（分）；0 = 无参照价，不参与。
    pub target_receive_fen: i64,
    /// 目标买家支付价（分）。
    pub target_price_fen: i64,
    /// change / same / no_quote。
    pub action: String,
}

/// 账号上下文：一次写操作要用到的 cookie / steamid / sessionid。
struct AccountContext {
    cookie: String,
    steamid: String,
    sessionid: String,
    suser: String,
}

async fn context(store: &LocalAccountStore, account_id: i64) -> Result<AccountContext, String> {
    let account = store.account_view(account_id)?;
    let cred = store.credential_by_id(account_id)?;
    let cookie = cred.old_cookie.trim().to_string();
    if cookie.is_empty() {
        return Err("该账号未登录 Steam（无 Cookie），请先登录".to_string());
    }
    let steamid = if cred.steamid.trim().is_empty() {
        account.steamid.clone()
    } else {
        cred.steamid.trim().to_string()
    };
    if steamid.is_empty() {
        return Err("该账号缺少 steamid，请先完成一次登录".to_string());
    }
    // sessionid：Steam 市场用它做 CSRF 校验（请求体里的 sessionid 必须等于 cookie 里同名值）。
    // 开源登录流程只产出 steamLoginSecure、没有 sessionid，所以写操作前补齐并回写本地库。
    let resolved = proxy::resolve(store).await;
    let (cookie, sessionid) = ensure_session_id(store, account_id, &cookie, &resolved).await?;
    Ok(AccountContext {
        cookie,
        steamid,
        sessionid,
        suser: account.suser.clone(),
    })
}


fn proxy_url(resolved: &ResolvedProxy) -> Option<&str> {
    match resolved {
        ResolvedProxy::Use(url) => Some(url.as_str()),
        ResolvedProxy::Direct => None,
    }
}

/// 拉取本账号在 Steam 市场的全部在售挂单，整表替换本地快照，返回落库条数。
///
/// 替换前先和旧快照做差分：旧有新无的挂单记进 `steam_listing_gone`——
/// 已成交 / 被撤单 / 审核未过在官方接口里无法区分，这里只记事实、不猜原因。
pub async fn refresh_my_listings(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<usize, String> {
    let ctx = context(store, account_id).await?;
    let old = store.list_steam_listings(Some(account_id)).unwrap_or_default();
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitMarketClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("Steam 市场客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    let scan = client
        .fetch_sell_orders(&ctx.cookie)
        .await
        .map_err(|e| format!("读取 Steam 在售单失败 (代理 {proxy_label}): {e}"))?;
    let listings: Vec<SteamListing> = scan
        .orders
        .iter()
        .map(|o| SteamListing {
            listingid: o.listingid.clone(),
            account_id,
            suser: ctx.suser.clone(),
            assetid: o.assetid.clone(),
            market_hash_name: o.hashname.clone(),
            price_fen: o.price_fen,
            receive_fen: receive_from_buyer(o.price_fen),
            updated_at: String::new(),
        })
        .collect();
    let live: std::collections::HashSet<&str> =
        listings.iter().map(|l| l.listingid.as_str()).collect();
    let gone: Vec<SteamListing> = old
        .into_iter()
        .filter(|o| !live.contains(o.listingid.as_str()))
        .collect();
    store.replace_steam_listings(account_id, &listings)?;
    if !gone.is_empty() {
        store.mark_listings_gone(account_id, &ctx.suser, &gone)?;
    }
    Ok(listings.len())
}

/// 读取 Steam 钱包余额并落一条快照（余额、待处理）。
pub async fn fetch_wallet(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<SteamWallet, String> {
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitMarketClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("Steam 市场客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    let info = client
        .fetch_wallet(&ctx.cookie)
        .await
        .map_err(|e| format!("读取钱包失败 (代理 {proxy_label}): {e}"))?;
    store.save_wallet(account_id, &ctx.suser, info.balance_fen, info.delayed_fen)?;
    Ok(store.latest_wallet(account_id)?.unwrap_or_default())
}

/// 本地最近一次钱包快照（不联网）。
pub fn latest_wallet(store: &LocalAccountStore, account_id: i64) -> Result<Option<SteamWallet>, String> {
    store.latest_wallet(account_id)
}

/// 一次成交流水刷新结果。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct HistoryRefresh {
    /// 本次从 Steam 拉到的成交事件数。
    pub fetched: usize,
    /// 去重后新写入本地的条数。
    pub added: usize,
    /// 是否没能取全（429 惩罚回退 SSR 只拿到前 50 条）。
    pub incomplete: bool,
    /// 实际翻了几页（每页 50 条）。
    pub pages: usize,
}

/// 拉取 Steam 市场成交流水并落库。
///
/// 走 `/market/actions?q=QueryMyHistory` 翻页（新版接口）。第一页就 429 时 kit 会回退
/// SSR 历史页，只拿得到前 50 条，此时 `incomplete=true`。
pub async fn refresh_history(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<HistoryRefresh, String> {
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitMarketClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("Steam 市场客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    let scan = client
        .fetch_history(&ctx.cookie)
        .await
        .map_err(|e| format!("读取成交流水失败 (代理 {proxy_label}): {e}"))?;
    let rows: Vec<SteamMarketEvent> = scan
        .events
        .iter()
        .map(|e| SteamMarketEvent {
            kind: e.kind.clone(),
            market_hash_name: e.market_hash_name.clone(),
            listingid: e.listingid.clone(),
            classid: e.classid.clone(),
            instanceid: e.instanceid.clone(),
            appid: e.appid,
            price_fen: e.price_fen,
            time_ms: e.time_ms,
            event_date: String::new(),
        })
        .collect();
    let added = store.insert_market_events(account_id, &ctx.suser, &rows)?;
    Ok(HistoryRefresh {
        fetched: scan.events.len(),
        added,
        incomplete: scan.incomplete,
        pages: scan.pages,
    })
}

/// 本地成交流水（不联网），按时间倒序。
pub fn list_history(
    store: &LocalAccountStore,
    account_id: i64,
    limit: i64,
) -> Result<Vec<SteamMarketEvent>, String> {
    store.list_market_events(account_id, limit)
}

/// 已从市场消失的挂单（本地记录，不代表一定成交）。
pub fn list_gone(store: &LocalAccountStore, account_id: i64) -> Result<Vec<SteamListing>, String> {
    store.list_gone_listings(account_id)
}

/// 读取本地 Steam 在售快照；`account_id` 为 None 时返回全部。
pub fn list_my_listings(
    store: &LocalAccountStore,
    account_id: Option<i64>,
) -> Result<Vec<SteamListing>, String> {
    store.list_steam_listings(account_id)
}

/// 上架一件库存物品。`receive_fen` 为卖家到手价（分），返回 listingid。
/// 上架结果：listingid 与服务端给的确认备注分开返回。
/// 备注不能拼进 listingid —— 前端和撤单/改价都要拿纯 id 用。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ListOutcome {
    pub listingid: String,
    /// 自动确认的结果说明（中文，直接给 UI 展示）。
    pub note: String,
}

pub async fn list_item(
    store: &LocalAccountStore,
    account_id: i64,
    assetid: &str,
    receive_fen: i64,
) -> Result<ListOutcome, String> {
    let assetid = assetid.trim();
    if assetid.is_empty() {
        return Err("assetid 为空".to_string());
    }
    if receive_fen <= 0 {
        return Err("到手价必须大于 0".to_string());
    }
    if buyer_from_receive(receive_fen) < MIN_BUYER_FEN {
        return Err(format!(
            "到手价过低：买家需支付至少 {} 分，当前换算后不足",
            MIN_BUYER_FEN
        ));
    }
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitMarketClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("Steam 市场客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    let listingid = client
        .sell_item(
            &ctx.cookie,
            &ctx.sessionid,
            &ctx.steamid,
            APPID,
            assetid,
            receive_fen,
        )
        .await
        .map_err(|e| format!("上架失败 (代理 {proxy_label}): {e}"))?;
    // 上架成功后 Steam 要求手机确认（SDA）才真正进市场。这里顺手确认一次：
    // 不确认的话物品还在库存里、市场也查不到挂单，属于"幽灵挂单"。
    let note = match crate::trade::accept_market_confirmations(store, account_id, Some(&listingid)).await {
        Ok(0) => "已提交，暂无待确认项".to_string(),
        Ok(n) => format!("已自动确认 {n} 条"),
        Err(e) => format!("提交成功，但自动确认失败：{e}（请到确认页手动批准）"),
    };
    Ok(ListOutcome { listingid, note })
}

/// 撤下一条在售挂单。
pub async fn cancel(
    store: &LocalAccountStore,
    account_id: i64,
    listingid: &str,
) -> Result<(), String> {
    let listingid = listingid.trim();
    if listingid.is_empty() {
        return Err("listingid 为空".to_string());
    }
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitMarketClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("Steam 市场客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    client
        .cancel_listing(&ctx.cookie, &ctx.sessionid, listingid)
        .await
        .map_err(|e| format!("撤单失败 (代理 {proxy_label}): {e}"))
}

/// 改价：先把原挂单撤下，再按新到手价重新挂上，返回新的 listingid。
///
/// 撤单成功后若重新上架失败，物品会回到库存（不会丢），调用方可稍后重试上架。
pub async fn reprice(
    store: &LocalAccountStore,
    account_id: i64,
    listingid: &str,
    assetid: &str,
    receive_fen: i64,
) -> Result<String, String> {
    cancel(store, account_id, listingid).await?;
    match list_item(store, account_id, assetid, receive_fen).await {
        Ok(outcome) => Ok(outcome.listingid),
        Err(e) => Err(format!(
            "旧挂单已撤下，但按新价重新上架失败（物品已回到库存，可再次上架）：{e}"
        )),
    }
}

/// 生成改价计划：对每件在售挂单按「参照价 × 系数、底价兜底」算目标价。
pub fn plan_reprices(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<Vec<RepricePlan>, String> {
    let listings = store.list_steam_listings(Some(account_id))?;
    let items = store.all_inventory_items()?;
    let mut quotes: HashMap<String, i64> = HashMap::new();
    for it in &items {
        if it.sellprice_fen > 0 && !it.market_name.is_empty() {
            quotes.insert(it.market_name.clone(), it.sellprice_fen);
        }
    }
    let markup_pct = store
        .get_config(MARKUP_KEY)?
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(100);
    let global_floor = store
        .get_config(GLOBAL_FLOOR_KEY)?
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0);

    let mut out = Vec::new();
    for l in listings {
        let quote = quotes.get(&l.market_hash_name).copied().unwrap_or(0);
        let (item_floor, _) = store.get_price_limit(&l.market_hash_name)?;
        let floor = if item_floor > 0 { item_floor } else { global_floor };
        let (target_receive, action) =
            decide_target(l.receive_fen, quote, floor, markup_pct);
        out.push(RepricePlan {
            listingid: l.listingid.clone(),
            assetid: l.assetid.clone(),
            market_hash_name: l.market_hash_name.clone(),
            current_price_fen: l.price_fen,
            current_receive_fen: l.receive_fen,
            target_receive_fen: target_receive,
            target_price_fen: buyer_from_receive(target_receive),
            action: action.to_string(),
        });
    }
    Ok(out)
}

/// 改价执行结果。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ApplyRepriceResult {
    /// 实际发起改价的件数。
    pub changed: usize,
    /// 参照价缺失 / 已是最优价而跳过的件数。
    pub skipped: usize,
    /// 逐件失败原因。
    pub errors: Vec<String>,
}

/// 执行改价计划。`assetids` 为 None 表示全部 `change` 项。
pub async fn apply_reprices(
    store: &LocalAccountStore,
    account_id: i64,
    assetids: Option<&[String]>,
) -> Result<ApplyRepriceResult, String> {
    let plans = plan_reprices(store, account_id)?;
    let mut result = ApplyRepriceResult::default();
    for plan in plans {
        if plan.action != "change" {
            result.skipped += 1;
            continue;
        }
        if let Some(only) = assetids {
            if !only.iter().any(|a| a == &plan.assetid) {
                result.skipped += 1;
                continue;
            }
        }
        match reprice(
            store,
            account_id,
            &plan.listingid,
            &plan.assetid,
            plan.target_receive_fen,
        )
        .await
        {
            Ok(_) => result.changed += 1,
            Err(e) => result
                .errors
                .push(format!("{} [{}]: {}", plan.market_hash_name, plan.assetid, e)),
        }
    }
    Ok(result)
}

/// 可上架候选：库存里可市场交易、且当前不在 STEAM 在售快照中的饰品。
#[derive(Debug, Clone, serde::Serialize)]
pub struct MarketCandidate {
    pub assetid: String,
    pub market_hash_name: String,
    pub item_type: String,
    pub icon_url: String,
    /// BUFF 最低在售价（分），0 = 暂无参照价。
    pub quote_fen: i64,
    /// 按当前定价口径算出的建议到手价（分），0 = 无法定价。
    pub suggest_receive_fen: i64,
    pub suggest_price_fen: i64,
}

/// 列出该账号可上架的候选（本地计算，不联网）。
pub fn list_candidates(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<Vec<MarketCandidate>, String> {
    let items = store.inventory_items(account_id)?;
    let listings = store.list_steam_listings(Some(account_id))?;
    let listed: std::collections::HashSet<String> =
        listings.iter().map(|l| l.assetid.clone()).collect();
    let markup_pct = store
        .get_config(MARKUP_KEY)?
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(100);
    let global_floor = store
        .get_config(GLOBAL_FLOOR_KEY)?
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0);

    let mut out = Vec::new();
    for it in items {
        if !it.marketable || listed.contains(&it.assetid) {
            continue;
        }
        let (item_floor, _) = store.get_price_limit(&it.market_name)?;
        let floor = if item_floor > 0 { item_floor } else { global_floor };
        let (suggest_receive, _) = decide_target(0, it.sellprice_fen, floor, markup_pct);
        out.push(MarketCandidate {
            assetid: it.assetid.clone(),
            market_hash_name: it.market_name.clone(),
            item_type: it.item_type.clone(),
            icon_url: it.icon_url.clone(),
            quote_fen: it.sellprice_fen,
            suggest_receive_fen: suggest_receive,
            suggest_price_fen: buyer_from_receive(suggest_receive),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fee_matches_measured_samples() {
        // 实测样本（同一账号两笔真实成交）：到手 13 → 买家 16；到手 200 → 买家 205。
        assert_eq!(buyer_from_receive(13), 16);
        assert_eq!(buyer_from_receive(200), 205);
        // 反解回来要贴住原值（单调、不过冲）。
        assert_eq!(receive_from_buyer(16), 13); // 16 分里最低费 3 分，最大到手 13
        assert_eq!(receive_from_buyer(205), 200);
        // 低于最低费的极小价格：买家价 = 到手 + 3。
        assert_eq!(buyer_from_receive(1), 4);
    }

    #[test]
    fn zero_and_negative_prices_are_zero() {
        assert_eq!(receive_from_buyer(0), 0);
        assert_eq!(buyer_from_receive(0), 0);
        assert_eq!(receive_from_buyer(-5), 0);
    }

    #[test]
    fn decide_target_follows_quote_with_markup() {
        // 参照 1000，系数 90% → 900
        assert_eq!(decide_target(1000, 1000, 0, 90), (900, "change"));
        // 已等于目标 → same
        assert_eq!(decide_target(900, 1000, 0, 90), (900, "same"));
    }

    #[test]
    fn decide_target_respects_floor() {
        // 系数 80% 得出 800，但底线 950 → 取 950
        assert_eq!(decide_target(1000, 1000, 950, 80), (950, "change"));
        // 无参照价 → 不动
        assert_eq!(decide_target(1000, 0, 950, 100), (0, "no_quote"));
    }

    #[test]
    fn decide_target_defaults_markup_to_100() {
        assert_eq!(decide_target(0, 1234, 0, 0), (1234, "change"));
    }
}
