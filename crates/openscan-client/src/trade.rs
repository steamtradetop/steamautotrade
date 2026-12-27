//! trade: 交易报价（发送 / 接受）与手机确认（SDA 批准）。
//!
//! 分层：
//!   - 协议动作在 steam-kit（`trade::offer`、`trade::steam_guard`）；
//!   - 这里负责取凭据、解密本地 SDA、组装物品，并把结果映射成 UI 需要的形状。
//!
//! 安全边界（报价会真实转移物品，比市场挂单风险高）：
//!   - 每个动作都必须由用户在界面上确认后才调用，后端不自动发、不自动接；
//!   - 确认（SDA）支持逐条与全部，但默认只批准调用方显式给出的 id 列表，
//!     不给"无参就全批"的默认路径。

use steam_kit::trade::incoming::KitOfferPageClient;
use steam_kit::trade::offer::{KitTradeAsset, KitTradeOfferClient};
use steam_kit::trade::KitConfirmationType;
use steam_kit::trade::{KitConfirmation, KitSteamGuardAccount};
use steam_login::decrypt_sda;

use crate::proxy::{self, ResolvedProxy};
use crate::salt;
use crate::store::LocalAccountStore;

/// CS2 的 appid（与库存扫描一致）。
pub const CS2_APPID: i64 = 730;
/// 普通库存所在 contextid（Steam JSON 里是字符串）。
const CONTEXT_NORMAL: &str = "2";

struct TradeContext {
    cookie: String,
    sessionid: String,
    steamid: String,
    suser: String,
    shared_secret: String,
    identity_secret: String,
}

fn proxy_url(resolved: &ResolvedProxy) -> Option<&str> {
    match resolved {
        ResolvedProxy::Use(url) => Some(url.as_str()),
        ResolvedProxy::Direct => None,
    }
}

async fn context(store: &LocalAccountStore, account_id: i64) -> Result<TradeContext, String> {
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
    // sessionid 与市场写链共用同一套补齐逻辑：报价/确认缺它同样会被判 Session mismatch。
    let resolved = proxy::resolve(store).await;
    let (cookie, sessionid) =
        crate::session::ensure_session_id(store, account_id, &cookie, &resolved).await?;
    if cred.sda.trim().is_empty() {
        return Err("该账号没有 SDA，无法批准手机确认".to_string());
    }
    let (salt_value, _) = salt::resolve_and_pin(store)?;
    let sda = decrypt_sda(&cred.sda, account.suser.trim(), &salt_value)
        .map_err(|e| format!("SDA 解密失败（本地 salt 可能变过）: {e}"))?;
    let shared_secret = sda
        .get("shared_secret")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let identity_secret = sda
        .get("identity_secret")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if identity_secret.is_empty() {
        return Err("SDA 缺 identity_secret，无法拉取待确认列表".to_string());
    }
    Ok(TradeContext {
        cookie,
        sessionid,
        steamid,
        suser: account.suser.clone(),
        shared_secret,
        identity_secret,
    })
}

/// 列报价只需要 cookie 与 steamid，不需要 SDA（SDA 只在批准确认时用）。
struct OfferContext {
    cookie: String,
    steamid: String,
}

async fn offer_context(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<OfferContext, String> {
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
    Ok(OfferContext { cookie, steamid })
}

/// 一条收到的报价（列表用）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct IncomingOfferView {
    pub tradeofferid: String,
    pub partner_steamid: String,
}

/// 列出收到的交易报价（最多 20 条，Steam 列表页只给第一页）。
pub async fn list_incoming(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<Vec<IncomingOfferView>, String> {
    let ctx = offer_context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitOfferPageClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("报价页面客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    let list = client
        .fetch_incoming(&ctx.cookie, &ctx.steamid)
        .await
        .map_err(|e| format!("读取收到的报价失败 (代理 {proxy_label}): {e}"))?;
    Ok(list
        .into_iter()
        .map(|o| IncomingOfferView {
            tradeofferid: o.tradeofferid,
            partner_steamid: o.partner_steamid,
        })
        .collect())
}

/// 校验对方 steamid64：17 位纯数字。
pub fn validate_partner(partner: &str) -> Result<String, String> {
    let p = partner.trim();
    if p.len() != 17 || !p.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("对方 SteamID 需要是 17 位数字，收到「{p}」"));
    }
    Ok(p.to_string())
}

/// 发送交易报价：把 `assetids` 里的库存物品给对方，返回 tradeofferid（可能为空）。
pub async fn send_offer(
    store: &LocalAccountStore,
    account_id: i64,
    partner_steamid: &str,
    assetids: &[String],
    message: &str,
) -> Result<Option<String>, String> {
    let partner = validate_partner(partner_steamid)?;
    if assetids.is_empty() {
        return Err("没有选择要送出的物品".to_string());
    }
    for a in assetids {
        if a.trim().is_empty() {
            return Err("物品 assetid 不能为空".to_string());
        }
    }
    let ctx = context(store, account_id).await?;
    if partner == ctx.steamid {
        return Err("不能给自己发报价".to_string());
    }
    let give: Vec<KitTradeAsset> = assetids
        .iter()
        .map(|a| KitTradeAsset::new(CS2_APPID, CONTEXT_NORMAL, a.trim(), 1))
        .collect();
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitTradeOfferClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("报价客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    let res = client
        .send_offer(&ctx.cookie, &ctx.sessionid, &partner, &give, message)
        .await
        .map_err(|e| format!("发送报价失败 (代理 {proxy_label}): {e}"))?;
    Ok(res.tradeofferid)
}

/// 接受一条收到的交易报价。
pub async fn accept_offer(
    store: &LocalAccountStore,
    account_id: i64,
    tradeofferid: &str,
    partner_steamid: &str,
) -> Result<(), String> {
    let offer = tradeofferid.trim();
    if offer.is_empty() || !offer.chars().all(|c| c.is_ascii_digit()) {
        return Err("tradeofferid 必须是数字".to_string());
    }
    let partner = validate_partner(partner_steamid)?;
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let proxy_label = proxy::describe(&resolved);
    let client = KitTradeOfferClient::new(proxy_url(&resolved), None)
        .map_err(|e| format!("报价客户端初始化失败 (代理 {proxy_label}): {e}"))?;
    client
        .accept_offer(&ctx.cookie, &ctx.sessionid, offer, &partner)
        .await
        .map_err(|e| format!("接受报价失败 (代理 {proxy_label}): {e}"))
}

fn guard(ctx: &TradeContext, resolved: &ResolvedProxy) -> Result<KitSteamGuardAccount, String> {
    let proxy_label = proxy::describe(resolved);
    KitSteamGuardAccount::new(
        ctx.suser.clone(),
        ctx.shared_secret.clone(),
        ctx.identity_secret.clone(),
        ctx.steamid.clone(),
    )
    .with_proxy(proxy_url(resolved))
    .map_err(|e| format!("SDA 客户端初始化失败 (代理 {proxy_label}): {e}"))
}

/// 拉取待确认动作（交易报价 / 市场上架等），供 UI 展示后逐条批准。
pub async fn list_confirmations(
    store: &LocalAccountStore,
    account_id: i64,
) -> Result<Vec<KitConfirmation>, String> {
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    guard(&ctx, &resolved)?
        .fetch_confirmations(&ctx.cookie)
        .await
        .map_err(|e| format!("拉取待确认失败: {e}"))
}

/// 批准"市场上架"类待确认项，返回批准条数。
///
/// 判定口径（实测）：Steam 有些市场挂单确认并不以 `MarketListing` 报出来，
/// 而是 `conf_type=Trade` + `sender_id=<listingid>`。所以两种都算市场类：
///   - `conf_type == MarketListing`；
///   - 给了 `listingid` 时，`sender_id == listingid`。
/// 交易报价确认（无对应 listingid）仍必须由用户逐条决定，不在这里顺手批。
pub async fn accept_market_confirmations(
    store: &LocalAccountStore,
    account_id: i64,
    listingid: Option<&str>,
) -> Result<usize, String> {
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let g = guard(&ctx, &resolved)?;
    let all = g
        .fetch_confirmations(&ctx.cookie)
        .await
        .map_err(|e| format!("拉取待确认失败: {e}"))?;
    let want = listingid.map(|v| v.trim()).filter(|v| !v.is_empty());
    let picked: Vec<KitConfirmation> = all
        .into_iter()
        .filter(|c| {
            c.conf_type == KitConfirmationType::MarketListing
                || want.map(|w| c.sender_id.as_deref() == Some(w)).unwrap_or(false)
        })
        .collect();
    if picked.is_empty() {
        return Ok(0);
    }
    let n = picked.len();
    g.accept_multiple_confirmations(&picked, &ctx.cookie)
        .await
        .map_err(|e| format!("批准市场确认失败: {e}"))?;
    Ok(n)
}

/// 批准指定的确认项；返回实际批准条数。
///
/// 只批 `ids` 里列出的项；`ids` 为空直接返回错误，不走"全批"。
pub async fn accept_confirmations(
    store: &LocalAccountStore,
    account_id: i64,
    ids: &[String],
) -> Result<usize, String> {
    if ids.is_empty() {
        return Err("没有指定要批准的确认项".to_string());
    }
    let ctx = context(store, account_id).await?;
    let resolved = proxy::resolve(store).await;
    let g = guard(&ctx, &resolved)?;
    let all = g
        .fetch_confirmations(&ctx.cookie)
        .await
        .map_err(|e| format!("拉取待确认失败: {e}"))?;
    let picked: Vec<KitConfirmation> = all
        .into_iter()
        .filter(|c| ids.iter().any(|i| i == &c.id))
        .collect();
    if picked.is_empty() {
        return Err("指定的确认项已不在待确认列表里（可能已被批准或过期）".to_string());
    }
    let n = picked.len();
    g.accept_multiple_confirmations(&picked, &ctx.cookie)
        .await
        .map_err(|e| format!("批准失败: {e}"))?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partner_must_be_17_digits() {
        assert!(validate_partner("76561198000000000").is_ok());
        assert!(validate_partner(" 76561198000000000 ").is_ok());
        assert!(validate_partner("7656119800000000").is_err());
        assert!(validate_partner("765611980000000001").is_err());
        assert!(validate_partner("7656119800000000a").is_err());
    }
}
