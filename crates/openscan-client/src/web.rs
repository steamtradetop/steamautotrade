//! Embedded local Web service (open source).
//! Binds to 127.0.0.1 only: account data and cookies stay on the user's machine.
//! Exposes account CRUD and a login trigger that calls the shared `steam-login` algorithm.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use steam_login::{
    decrypt_sda, encrypt_sda, generate_steam_code, AccountStore, PrintLogger, SteamLogin,
};
use tower_http::services::ServeDir;

use crate::buff_login::{BuffLoginManager, LoginStatus};
use crate::bufforder;
use crate::buffscan;
use crate::center::{self, CenterReport};
use crate::dict;
use crate::inventory;
use crate::market;
use crate::scansteam;
use crate::trade;
use crate::modules::{self, ModuleChangeOutcome};
use crate::price;
use crate::proxy::{self, ProxyMode, ResolvedProxy};
use crate::salt::{resolve_and_pin, salt_view, set_custom_salt};
use crate::store::{AccountView, InventoryItem, LocalAccountStore, StrategyRecord};
use crate::strategy::{self, DecisionResult, Direction, Quote};
use crate::update;

/// 批量估价的实时进度（前端轮询展示"正在扫哪一件"）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PriceProgress {
    /// 是否有一批估价正在进行。
    pub running: bool,
    /// 是否已结束（结束后保留最后一次汇总，供前端读取）。
    pub finished: bool,
    pub account_id: i64,
    /// 待扫描饰品总数（名称非空）。
    pub total: usize,
    pub scanned: usize,
    pub priced: usize,
    pub failed: usize,
    /// 当前正在扫描的饰品名。
    pub current: String,
    /// 本次使用的代理标签（不含账号密码）。
    pub proxy_used: String,
    pub total_sell_usd_fen: i64,
    /// 本轮已估价饰品按 Steam 中国区最低在售价合计（人民币分；精确口径，未取到则为 0）。
    pub total_sell_cny_fen: i64,
}

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<LocalAccountStore>,
    pub price_progress: Arc<Mutex<PriceProgress>>,
    pub buff_login: Arc<BuffLoginManager>,
    pub exe_dir: PathBuf,
}

#[derive(Debug, Deserialize)]
pub struct AddAccountInput {
    pub suser: String,
    pub pwd: String,
    pub sda: String,
    /// 可选 BUFF Cookie（仅本机保存，不发起 BUFF 请求）。
    pub cookiebuff: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BuffCookieInput {
    pub cookie: String,
}

#[derive(Debug, Deserialize)]
pub struct StateInput {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct SaltInput {
    /// Empty string clears the custom salt and falls back to the derived default.
    pub salt: String,
}

#[derive(Debug, Deserialize)]
pub struct LangInput {
    pub lang: String,
}

#[derive(Debug, Deserialize)]
pub struct ProxyInput {
    pub proxy: String,
    /// Optional mode (`auto` / `manual` / `off`). Old clients that omit it are inferred
    /// from whether a proxy URL was supplied.
    pub mode: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OrderbookQuery {
    #[serde(rename = "marketHashName")]
    pub market_hash_name: String,
    pub appid: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    #[serde(rename = "marketHashName")]
    pub market_hash_name: String,
    pub days: Option<i64>,
}

/// 本地成交流水查询参数。
#[derive(Debug, Deserialize)]
pub struct MarketHistoryQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct SellOrderQuery {
    pub account_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct BuyOrderQuery {
    pub account_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ReportQuery {
    /// 排序口径：`sell` 按卖出最优利润率，`buy` 按买入两侧价差；默认 sell。
    pub sort: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ApplySellOrdersInput {
    pub orders: Vec<bufforder::ApplyOrderInput>,
}

#[derive(Debug, Deserialize)]
pub struct ApplyBuyOrdersInput {
    pub orders: Vec<bufforder::ApplyBuyOrderInput>,
}

#[derive(Debug, Deserialize)]
pub struct DictSyncInput {
    /// 强制重新下载（忽略本地 sha256 比对）。
    pub force: Option<bool>,
}

/// 策略全局配置保存入参（金额单位为元；后端换算为分落库）。
#[derive(Debug, Deserialize)]
pub struct StrategyConfigInput {
    /// 策略档标签：conservative / balanced / aggressive；空表示沿用当前。
    pub profile: Option<String>,
    /// 全局默认最低卖价（元）；空或 0 表示不限。
    pub default_floor_yuan: Option<f64>,
    /// 全局默认最高买价（元）；空或 0 表示不限。
    pub default_ceiling_yuan: Option<f64>,
}

/// 单件底价 / 上限保存入参（金额单位为元；0 或空表示该侧继承全局默认）。
#[derive(Debug, Deserialize)]
pub struct PriceLimitInput {
    pub hashname: String,
    pub floor_yuan: Option<f64>,
    pub ceiling_yuan: Option<f64>,
}

/// Config key for the UI language preference (stored locally in SQLite).
const LANG_CONFIG_KEY: &str = "ui_lang";

/// 汇率（元/美元）本地配置 key；未设置或非法时兜底 `strategy::DEFAULT_USD_RATE`。
/// 中心自动取汇率值的对接位留在此处，首版只读本地配置。
const USD_RATE_CONFIG_KEY: &str = "usd_rate";

/// 读取本地配置汇率；缺省/非法返回兜底 5.0。
fn resolve_usd_rate(store: &LocalAccountStore) -> f64 {
    match store.get_config(USD_RATE_CONFIG_KEY) {
        Ok(Some(v)) => v
            .parse::<f64>()
            .ok()
            .filter(|r| *r > 0.0)
            .unwrap_or(strategy::DEFAULT_USD_RATE),
        _ => strategy::DEFAULT_USD_RATE,
    }
}

/// 策略全局配置键：策略档标签、全局默认底价 / 上限（人民币分）。
const STRATEGY_PROFILE_KEY: &str = "strategy_profile";
const DEFAULT_FLOOR_KEY: &str = "default_floor_fen";
const DEFAULT_CEILING_KEY: &str = "default_ceiling_fen";

/// 策略全局配置（本地，不上传中心）。金额存储为分，元仅用于展示。
#[derive(Debug, Clone, serde::Serialize)]
pub struct StrategyConfigView {
    pub profile: String,
    pub default_floor_fen: i64,
    pub default_ceiling_fen: i64,
    pub default_floor_yuan: f64,
    pub default_ceiling_yuan: f64,
}

fn read_fen_config(store: &LocalAccountStore, key: &str) -> i64 {
    match store.get_config(key) {
        Ok(Some(v)) => v.parse::<i64>().ok().unwrap_or(0).max(0),
        _ => 0,
    }
}

fn read_strategy_config(store: &LocalAccountStore) -> StrategyConfigView {
    let profile = store
        .get_config(STRATEGY_PROFILE_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    let default_floor_fen = read_fen_config(store, DEFAULT_FLOOR_KEY);
    let default_ceiling_fen = read_fen_config(store, DEFAULT_CEILING_KEY);
    StrategyConfigView {
        profile,
        default_floor_fen,
        default_ceiling_fen,
        default_floor_yuan: svcbase::fen_to_yuan(default_floor_fen),
        default_ceiling_yuan: svcbase::fen_to_yuan(default_ceiling_fen),
    }
}

/// 解析单件有效限制：单件为 0（未覆盖）时继承全局默认。
fn resolve_price_limits(
    store: &LocalAccountStore,
    hashname: &str,
    global: &StrategyConfigView,
) -> strategy::PriceLimits {
    let (pf, pc) = store.get_price_limit(hashname).unwrap_or((0, 0));
    strategy::PriceLimits {
        floor_fen: if pf > 0 { pf } else { global.default_floor_fen },
        ceiling_fen: if pc > 0 { pc } else { global.default_ceiling_fen },
    }
}

/// API message envelope.
#[derive(serde::Serialize)]
pub struct ApiMsg {
    pub ok: bool,
    pub message: String,
}

fn msg(ok: bool, message: impl Into<String>) -> Json<ApiMsg> {
    Json(ApiMsg {
        ok,
        message: message.into(),
    })
}

pub fn router(
    store: Arc<LocalAccountStore>,
    exe_dir: PathBuf,
    buff_login: Arc<BuffLoginManager>,
) -> Router {
    let state = AppState {
        store,
        price_progress: Arc::new(Mutex::new(PriceProgress::default())),
        buff_login,
        exe_dir,
    };
    Router::new()
        .route("/", get(index))
        .route("/api/accounts", get(list_accounts).post(add_account))
        .route("/api/accounts/:id", axum::routing::delete(delete_account))
        .route("/api/accounts/:id/login", post(login_account))
        .route("/api/accounts/:id/code", get(account_code))
        .route("/api/accounts/:id/buff-cookie", get(get_buff_cookie).post(save_buff_cookie))
        .route("/api/accounts/:id/buff-login/start", post(buff_login_start))
        .route("/api/accounts/:id/buff-login/status", get(buff_login_status))
        .route("/api/accounts/:id/buff-login/close", post(buff_login_close))
        .route("/api/accounts/:id/state", post(set_account_state))
        .route("/api/accounts/:id/activate", post(activate_account))
        .route("/api/accounts/:id/inventory", get(account_inventory))
        .route(
            "/api/accounts/:id/inventory/refresh",
            post(refresh_inventory),
        )
        .route("/api/inventory", get(list_inventory))
        .route("/api/inventory/refresh-all", post(refresh_all_inventory))
        .route("/api/inventory/price-all", post(price_all_inventory))
        .route("/api/inventory/price-all/status", get(price_all_status))
        .route("/api/strategy", get(list_strategy))
        .route("/api/strategy/rebuild", post(strategy_rebuild))
        .route("/api/report/compare", get(compare_report))
        .route(
            "/api/strategy/config",
            get(get_strategy_config).post(save_strategy_config),
        )
        .route(
            "/api/strategy/limits",
            get(list_price_limits).post(save_price_limit),
        )
        .route("/api/market/listings", get(market_listings))
        .route("/api/market/accounts/:id/listings/refresh", post(market_refresh))
        .route("/api/market/accounts/:id/candidates", get(market_candidates))
        .route("/api/market/accounts/:id/wallet", get(market_wallet))
        .route(
            "/api/market/accounts/:id/wallet/refresh",
            post(market_wallet_refresh),
        )
        .route("/api/market/accounts/:id/listings/gone", get(market_gone))
        .route("/api/market/accounts/:id/history", get(market_history))
        .route(
            "/api/market/accounts/:id/history/refresh",
            post(market_history_refresh),
        )
        .route("/api/market/accounts/:id/list", post(market_list))
        .route("/api/market/accounts/:id/cancel", post(market_cancel))
        .route("/api/market/accounts/:id/reprice", post(market_reprice))
        .route("/api/market/accounts/:id/reprice/plan", get(market_plan))
        .route("/api/market/accounts/:id/reprice/apply", post(market_apply))
        .route("/api/sell-orders", get(list_sell_orders))
        .route(
            "/api/accounts/:id/sell-orders/refresh",
            post(refresh_sell_orders),
        )
        .route(
            "/api/accounts/:id/sell-orders/plan",
            get(plan_sell_orders),
        )
        .route(
            "/api/accounts/:id/sell-orders/apply",
            post(apply_sell_orders),
        )
        .route("/api/buy-orders", get(list_buy_orders))
        .route(
            "/api/accounts/:id/buy-orders/refresh",
            post(refresh_buy_orders),
        )
        .route(
            "/api/accounts/:id/buy-orders/plan",
            get(plan_buy_orders),
        )
        .route(
            "/api/accounts/:id/buy-orders/apply",
            post(apply_buy_orders),
        )
        .route(
            "/api/trade/accounts/:id/offer/incoming",
            get(trade_incoming),
        )
        .route("/api/trade/accounts/:id/offer/send", post(trade_send_offer))
        .route(
            "/api/trade/accounts/:id/offer/accept",
            post(trade_accept_offer),
        )
        .route(
            "/api/trade/accounts/:id/confirmations",
            get(trade_confirmations),
        )
        .route(
            "/api/trade/accounts/:id/confirmations/accept",
            post(trade_accept_confirmations),
        )
        .route("/api/salt", get(get_salt).post(set_salt))
        .route("/api/proxy", get(get_proxy).post(set_proxy))
        .route("/api/price/status", get(price_status))
        .route("/api/price/sync", post(price_sync))
        .route("/api/lang", get(get_lang).post(set_lang))
        .route("/api/pricing/orderbook", get(orderbook_lookup))
        .route("/api/pricing/buff", get(buff_lookup))
        .route("/api/pricing/history", get(pricing_history))
        .route("/api/dict/status", get(dict_status))
        .route("/api/dict/sync", post(dict_sync))
        .route("/api/dict/lookup", get(dict_lookup))
        .route(
            "/api/modules",
            get(list_modules),
        )
        .route(
            "/api/modules/:id/enable",
            post(enable_module),
        )
        .route(
            "/api/modules/:id/disable",
            post(disable_module),
        )
        .route("/api/update/check", get(check_update))
        .route("/api/update/install", post(install_update))
        .nest_service("/static", ServeDir::new("static"))
        .with_state(state)
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

async fn list_accounts(State(st): State<AppState>) -> Result<Json<Vec<AccountView>>, Response> {
    match st.store.list() {
        Ok(list) => Ok(Json(list)),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e).into_response()),
    }
}

async fn add_account(State(st): State<AppState>, Json(input): Json<AddAccountInput>) -> Response {
    let sda_input = input.sda.trim();
    let buff_cookie = input.cookiebuff.unwrap_or_default().trim().to_string();

    // 重复绑定校验：同一登录名不允许重复添加。
    match st.store.exists_suser(&input.suser) {
        Ok(true) => return (StatusCode::CONFLICT, msg(false, "account already exists")).into_response(),
        Ok(false) => {}
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }

    // Two accepted forms for the SDA field:
    //   1. Plaintext JSON (e.g. maFile contents with "shared_secret") -> encrypt locally.
    //   2. Already-encrypted base64 ciphertext (e.g. exported from another system) -> store as-is.
    // Detect by trying to parse the trimmed input as JSON.
    let is_plain_json =
        !sda_input.is_empty() && serde_json::from_str::<serde_json::Value>(sda_input).is_ok();

    if !is_plain_json {
        // Already ciphertext (or empty): store verbatim, no encryption.
        return match st.store.add(&input.suser, &input.pwd, sda_input, &buff_cookie) {
            Ok(_) => msg(
                true,
                "account added (SDA stored as-is; set a matching salt if it was encrypted elsewhere)",
            )
            .into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
        };
    }

    // Plaintext JSON: insert first so first_suser reflects the real account, then pin the
    // salt (derived from that first account), then encrypt with the SAME salt used later
    // at login / code time. This guarantees encrypt and decrypt always agree.
    let id = match st.store.add(&input.suser, &input.pwd, "", &buff_cookie) {
        Ok(id) => id,
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    };
    let (salt, _) = match resolve_and_pin(&st.store) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };
    let cipher = match encrypt_sda(sda_input, input.suser.trim(), &salt) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                msg(false, format!("SDA encrypt failed: {}", e)),
            )
                .into_response()
        }
    };
    match st.store.update_sda(id, &cipher) {
        Ok(_) => msg(true, "account added (SDA JSON encrypted and saved locally)").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// Read the saved BUFF cookie back to the local UI (localhost only; not sent anywhere).
async fn get_buff_cookie(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match st.store.buff_cookie_by_id(id) {
        Ok(cookie) => Json(serde_json::json!({ "cookie": cookie })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// Save / replace the BUFF Cookie for an existing account (local only; no BUFF request).
async fn save_buff_cookie(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<BuffCookieInput>,
) -> Response {
    match st.store.update_buff_cookie(id, input.cookie.trim()) {
        Ok(_) => msg(true, "BUFF cookie saved locally").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// Enable / disable an account.
async fn set_account_state(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<StateInput>,
) -> Response {
    match st.store.set_state(id, input.enabled) {
        Ok(_) => msg(true, "account state updated").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// Mark one account as the local active account.
async fn activate_account(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match st.store.set_active(id) {
        Ok(_) => msg(true, "active account set").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// 弹出隔离浏览器窗口打开 BUFF 登录页。
async fn buff_login_start(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    if st.store.suser_by_id(id).is_err() {
        return (StatusCode::BAD_REQUEST, msg(false, "account id not found")).into_response();
    }
    match st.buff_login.start(&st.store, id, &st.exe_dir).await {
        Ok(status) => Json::<LoginStatus>(status).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// 轮询登录状态；取到 Cookie 自动回填本机。
async fn buff_login_status(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match st.buff_login.status(&st.store, id).await {
        Ok(status) => Json::<LoginStatus>(status).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// 关闭登录浏览器窗口并清理临时配置目录。
async fn buff_login_close(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match st.buff_login.close(id) {
        Ok(_) => msg(true, "buff login window closed").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

async fn delete_account(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match st.store.delete(id) {
        Ok(_) => msg(true, "account deleted").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// Trigger a login for one account. Returns the safe outcome (token lengths only, never values).
async fn login_account(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    let suser = match st.store.suser_by_id(id) {
        Ok(s) => s,
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    };
    // 禁用账号不允许发起登录。
    match st.store.is_enabled(id) {
        Ok(false) => return (StatusCode::FORBIDDEN, msg(false, "account disabled")).into_response(),
        Ok(true) => {}
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }

    // Resolve the local salt (user-set or derived); it is passed into the algorithm,
    // never hardcoded in the open-source login crate.
    let (salt, _) = match resolve_and_pin(&st.store) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };

    // Resolve the proxy according to the locally saved mode: auto-detect, manual URL, or off.
    let resolved = proxy::resolve_for_login(&st.store).await;
    let (forced_proxy, no_proxy) = match &resolved {
        ResolvedProxy::Use(url) => (Some(url.as_str()), false),
        ResolvedProxy::Direct => (None, true),
    };

    let logger = Arc::new(PrintLogger);
    let login = match SteamLogin::new_with_options(
        st.store.clone(),
        logger,
        salt,
        forced_proxy,
        no_proxy,
    ) {
        Ok(l) => l,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                msg(false, format!("proxy error: {}", e)),
            )
                .into_response()
        }
    };
    match login.login(&suser).await {
        Ok(outcome) => {
            // Only a successful login promotes the chosen proxy to "last working".
            proxy::remember_success(&st.store, &resolved);
            let proxy_used = match &resolved {
                ResolvedProxy::Use(url) => url.clone(),
                ResolvedProxy::Direct => "direct".to_string(),
            };
            let body = serde_json::json!({
                "ok": true,
                "message": "login successful, cookie saved locally",
                "steamid": outcome.steamid,
                "access_token_len": outcome.access_token_len,
                "refresh_token_len": outcome.refresh_token_len,
                "cookie_updated": outcome.cookie_updated,
                "proxy_used": proxy_used,
            });
            Json(body).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            msg(false, format!("login failed: {}", e)),
        )
            .into_response(),
    }
}

/// Generate the current Steam Guard 2FA code for one account, locally.
/// Decrypts the stored SDA with the local salt to obtain shared_secret, then computes TOTP.
/// Returns the code and the remaining seconds in the 30-second period for a UI countdown.
async fn account_code(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    let suser = match st.store.suser_by_id(id) {
        Ok(s) => s,
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    };
    let cred = match st.store.load(&suser).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    };
    if cred.sda.is_empty() {
        return (StatusCode::BAD_REQUEST, msg(false, "account has no SDA")).into_response();
    }
    let (salt, _) = match resolve_and_pin(&st.store) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };
    let sda = match decrypt_sda(&cred.sda, &suser, &salt) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                msg(false, format!("SDA decrypt failed: {}", e)),
            )
                .into_response()
        }
    };
    let shared_secret = match sda.get("shared_secret").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                msg(false, "SDA missing shared_secret"),
            )
                .into_response()
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match generate_steam_code(shared_secret, Some(now)) {
        Ok(code) => {
            let body = serde_json::json!({
                "ok": true,
                "code": code,
                "period": 30,
                "remaining": 30 - (now % 30),
            });
            Json(body).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            msg(false, format!("code generation failed: {}", e)),
        )
            .into_response(),
    }
}

/// Cached inventory overview for every account. The UI merges this with `/api/accounts`.
async fn list_inventory(State(st): State<AppState>) -> Response {
    match st.store.inventory_summaries() {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// Cached inventory summary and item list for one account.
async fn account_inventory(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    let summary = match st.store.inventory_summary(id) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };
    let items = match st.store.inventory_items(id) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };
    Json(serde_json::json!({ "ok": true, "summary": summary, "items": items })).into_response()
}

/// Refresh one account's CS2 inventory from Steam and cache it locally.
async fn refresh_inventory(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match st.store.is_enabled(id) {
        Ok(false) => return (StatusCode::FORBIDDEN, msg(false, "account disabled")).into_response(),
        Ok(true) => {}
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
    let cred = match st.store.credential_by_id(id) {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    };
    match inventory::refresh_account(st.store.clone(), id).await {
        Ok(snapshot) => {
            let summary = st.store.inventory_summary(id).ok().flatten();
            Json(serde_json::json!({
                "ok": true,
                "message": "inventory refreshed and cached locally",
                "summary": summary,
                "total_items": snapshot.total_items,
                "tradable_items": snapshot.tradable_items,
            }))
            .into_response()
        }
        Err(e) => {
            let _ = st.store.mark_inventory_error(id, &cred.steamid, &e);
            (
                StatusCode::BAD_GATEWAY,
                msg(false, format!("inventory refresh failed: {}", e)),
            )
                .into_response()
        }
    }
}

/// Refresh all accounts sequentially with a small delay to avoid hammering Steam.
async fn refresh_all_inventory(State(st): State<AppState>) -> Response {
    let accounts = match st.store.list() {
        Ok(list) => list,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };
    if accounts.is_empty() {
        return msg(true, "no accounts to refresh").into_response();
    }

    let mut results = Vec::new();
    let mut ok_count = 0usize;
    let mut failed_count = 0usize;
    for (idx, account) in accounts.iter().enumerate() {
        if idx > 0 {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        match inventory::refresh_account(st.store.clone(), account.id).await {
            Ok(snapshot) => {
                ok_count += 1;
                results.push(serde_json::json!({
                    "account_id": account.id,
                    "suser": account.suser,
                    "ok": true,
                    "total_items": snapshot.total_items,
                    "tradable_items": snapshot.tradable_items,
                }));
            }
            Err(e) => {
                failed_count += 1;
                let _ = st
                    .store
                    .mark_inventory_error(account.id, &account.steamid, &e);
                results.push(serde_json::json!({
                    "account_id": account.id,
                    "suser": account.suser,
                    "ok": false,
                    "error": e,
                }));
            }
        }
    }

    Json(serde_json::json!({
        "ok": true,
        "message": format!("inventory refresh finished: {} ok, {} failed", ok_count, failed_count),
        "results": results,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct PriceAllInput {
    /// 只估价指定账号；为空则估价所有已缓存库存。
    pub account_id: Option<i64>,
}

/// 把本地决策结果组装为决策记录并回写（algorithm 固定 buysell，state=完成）。
fn persist_strategy(store: &LocalAccountStore, result: &DecisionResult) {
    let direction = match result.direction {
        Direction::SellSteam => "sell_steam",
        Direction::SellBuff => "sell_buff",
        Direction::Skip => "skip",
    };
    let record = StrategyRecord {
        hashname: result.hashname.clone(),
        algorithm: "buysell".to_string(),
        // 表内 price 存“目标平台实际要挂的价”（人民币分）；skip 时为 0。
        price: result.target_sell_fen,
        decision: result.reason.clone(),
        tier: result.tier.clone(),
        priority: result.priority,
        nexttime: String::new(),
        state: 2,
        runcount: 0,
        lastruntime: String::new(),
        uptime: String::new(),
        s2b: result.s2b,
        b2s: result.b2s,
        bper: result.bper,
        sper: result.sper,
        steam_sell_fen: result.steam_sell_fen,
        steam_receive_fen: result.steam_receive_fen,
        buff_sell_fen: result.buff_sell_fen,
        buff_receive_fen: result.buff_receive_fen,
        target_sell_fen: result.target_sell_fen,
        target_receive_fen: result.target_receive_fen,
        cost: result.cost,
        direction: direction.to_string(),
        buy_price: result.buy_price,
        below_floor: result.below_floor,
        above_ceiling: result.above_ceiling,
    };
    let _ = store.upsert_strategy(&record, result.cooldown_hours);
}

/// 列出本地策略决策结果（只读展示，不下单）。
async fn list_strategy(State(st): State<AppState>) -> Response {
    match st.store.list_strategy() {
        Ok(rows) => Json(serde_json::json!({ "ok": true, "items": rows })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 用本机已扫价数据重建策略决策：纯本地计算，零网络请求。
///
/// 批量估价要打 Steam 盘口（受出口限流约束，25 件约 3 分钟），而决策只用库里已有的
/// 卖一/买一/BUFF 价，所以调口径、改参数后不必重扫，直接重建即可看到新建议。
async fn strategy_rebuild(State(st): State<AppState>) -> Response {
    let items = match st.store.all_inventory_items() {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };
    let rate = resolve_usd_rate(&st.store);
    let global_config = read_strategy_config(&st.store);

    // 同名聚合（跨账号）：价格补缺取非零优先。
    let mut agg: HashMap<String, InventoryItem> = HashMap::new();
    for it in items {
        let key = if !it.market_name.is_empty() {
            it.market_name.clone()
        } else {
            it.name.clone()
        };
        let entry = agg.entry(key).or_insert_with(|| it.clone());
        if entry.sellprice_fen == 0 {
            entry.sellprice_fen = it.sellprice_fen;
        }
        if entry.buffbuy_fen == 0 {
            entry.buffbuy_fen = it.buffbuy_fen;
        }
        if entry.buff_sell_num == 0 {
            entry.buff_sell_num = it.buff_sell_num;
        }
        if entry.buff_buy_num == 0 {
            entry.buff_buy_num = it.buff_buy_num;
        }
        if entry.steamsell == 0 {
            entry.steamsell = it.steamsell;
        }
        if entry.steambuy == 0 {
            entry.steambuy = it.steambuy;
        }
        if entry.steamsellnum == 0 {
            entry.steamsellnum = it.steamsellnum;
        }
        if entry.steambuynum == 0 {
            entry.steambuynum = it.steambuynum;
        }
        if entry.steamsell_cny == 0 {
            entry.steamsell_cny = it.steamsell_cny;
        }
    }

    let mut done = 0usize;
    let mut skipped = 0usize;
    for (key, it) in agg {
        let quote = Quote {
            hashname: if it.market_name.is_empty() {
                it.name.clone()
            } else {
                it.market_name.clone()
            },
            steamsell: it.steamsell,
            steamsell_cny: it.steamsell_cny,
            steambuy: it.steambuy,
            steambuynum: it.steambuynum,
            steamsellnum: it.steamsellnum,
            buffsell: it.sellprice_fen,
            buffbuy: it.buffbuy_fen,
            buff_sell_num: it.buff_sell_num,
            buff_buy_num: it.buff_buy_num,
            buyrmb: 0,
        };
        // 两侧都没价的不进决策表（没数据可算）。
        if quote.steamsell <= 0 && quote.buffsell <= 0 {
            skipped += 1;
            continue;
        }
        let limits = resolve_price_limits(&st.store, &key, &global_config);
        let result = strategy::decide_with_limits(&quote, rate, limits);
        persist_strategy(&st.store, &result);
        done += 1;
    }

    Json(serde_json::json!({
        "ok": true,
        "rebuilt": done,
        "skipped": skipped,
        "usd_rate": rate,
    }))
    .into_response()
}

/// 跨平台比价报表：基于本机已扫价饰品（跨账号按饰品名聚合），并列买卖双向价差/利润率。
/// 纯本地计算，不发起任何网络请求；两侧都无价的饰品不列入。
async fn compare_report(State(st): State<AppState>, Query(q): Query<ReportQuery>) -> Response {
    let items = match st.store.all_inventory_items() {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };
    let rate = resolve_usd_rate(&st.store);

    // 同名聚合（跨账号）：价格补缺取非零优先，持有数量累加，图标/时间取有值者。
    let mut agg: HashMap<String, InventoryItem> = HashMap::new();
    for it in items {
        let key = if !it.market_name.is_empty() {
            it.market_name.clone()
        } else {
            it.name.clone()
        };
        let entry = agg.entry(key).or_insert_with(|| it.clone());
        if entry.sellprice_fen == 0 {
            entry.sellprice_fen = it.sellprice_fen;
        }
        if entry.buffbuy_fen == 0 {
            entry.buffbuy_fen = it.buffbuy_fen;
        }
        if entry.buff_sell_num == 0 {
            entry.buff_sell_num = it.buff_sell_num;
        }
        if entry.buff_buy_num == 0 {
            entry.buff_buy_num = it.buff_buy_num;
        }
        if entry.steamsell == 0 {
            entry.steamsell = it.steamsell;
        }
        if entry.steambuy == 0 {
            entry.steambuy = it.steambuy;
        }
        if entry.steamsellnum == 0 {
            entry.steamsellnum = it.steamsellnum;
        }
        if entry.steambuynum == 0 {
            entry.steambuynum = it.steambuynum;
        }
        entry.amount += it.amount;
        if entry.icon_url.is_empty() {
            entry.icon_url = it.icon_url;
        }
        if entry.price_at.is_empty() {
            entry.price_at = it.price_at;
        }
    }

    let sort = q.sort.unwrap_or_else(|| "sell".to_string());
    let mut rows: Vec<serde_json::Value> = Vec::new();
    for (key, it) in agg {
        let quote = Quote {
            hashname: it.name.clone(),
            steamsell: it.steamsell,
            steamsell_cny: it.steamsell_cny,
            steambuy: it.steambuy,
            steambuynum: it.steambuynum,
            steamsellnum: it.steamsellnum,
            buffsell: it.sellprice_fen,
            buffbuy: it.buffbuy_fen,
            buff_sell_num: it.buff_sell_num,
            buff_buy_num: it.buff_buy_num,
            buyrmb: 0,
        };
        let m = strategy::compare_metrics(&quote, rate);
        if !m.has_sell && !m.has_buy {
            continue;
        }
        rows.push(serde_json::json!({
            "hashname": key,
            "name": it.name,
            "icon_url": it.icon_url,
            "amount": it.amount,
            "steamsell": m.steamsell,
            "steambuy": m.steambuy,
            "steamsellnum": m.steamsellnum,
            "steambuynum": m.steambuynum,
            "buffsell": m.buffsell,
            "buffbuy": m.buffbuy,
            "buff_sell_num": m.buff_sell_num,
            "buff_buy_num": m.buff_buy_num,
            "sell_buff_pct": m.sell_buff_pct,
            "sell_steam_pct": m.sell_steam_pct,
            "sell_best_pct": m.sell_best_pct,
            "suggested_sell_fen": m.suggested_sell_fen,
            "buy_buff_fen": m.buy_buff_fen,
            "buy_steam_rmb_fen": m.buy_steam_rmb_fen,
            "buy_best_fen": m.buy_best_fen,
            "buy_spread_pct": m.buy_spread_pct,
            "buy_high_side": m.buy_high_side,
            "has_sell": m.has_sell,
            "has_buy": m.has_buy,
            "price_at": it.price_at,
        }));
    }

    match sort.as_str() {
        "buy" => rows.sort_by(|a, b| {
            b["buy_spread_pct"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&a["buy_spread_pct"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        _ => rows.sort_by(|a, b| {
            b["sell_best_pct"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&a["sell_best_pct"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
    }

    Json(serde_json::json!({ "ok": true, "sort": sort, "items": rows })).into_response()
}

/// 读取本地在售单快照（可选按账号过滤）。
// ===== Steam 社区市场（L2）：在售快照 / 上架 / 撤单 / 改价 =====

#[derive(Debug, Deserialize)]
pub struct MarketListingsQuery {
    pub account_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct MarketListInput {
    pub assetid: String,
    /// 卖家到手价（人民币分）。
    pub receive_fen: i64,
}

#[derive(Debug, Deserialize)]
pub struct MarketCancelInput {
    pub listingid: String,
}

#[derive(Debug, Deserialize)]
pub struct MarketRepriceInput {
    pub listingid: String,
    pub assetid: String,
    /// 新的卖家到手价（人民币分）。
    pub receive_fen: i64,
}

#[derive(Debug, Deserialize)]
pub struct MarketApplyInput {
    /// None = 计划里所有判定为需改价的条目。
    #[serde(default)]
    pub assetids: Option<Vec<String>>,
}

/// 账号可用性校验：禁用账号不允许发起市场写操作。
fn market_guard(st: &AppState, id: i64) -> Option<Response> {
    match st.store.is_enabled(id) {
        Ok(true) => None,
        Ok(false) => Some((StatusCode::FORBIDDEN, msg(false, "account disabled")).into_response()),
        Err(e) => Some((StatusCode::BAD_REQUEST, msg(false, e)).into_response()),
    }
}

/// 本地 Steam 在售挂单快照（只读，不联网）。
async fn market_listings(
    State(st): State<AppState>,
    Query(q): Query<MarketListingsQuery>,
) -> Response {
    match market::list_my_listings(&st.store, q.account_id) {
        Ok(rows) => Json(serde_json::json!({ "ok": true, "items": rows })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 拉取本账号在 Steam 市场的在售单并落库（只读前置，不发起上架 / 撤单）。
async fn market_refresh(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match market::refresh_my_listings(&st.store, id).await {
        Ok(count) => Json(serde_json::json!({
            "ok": true,
            "count": count,
            "items": market::list_my_listings(&st.store, Some(id)).unwrap_or_default(),
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 上架一件库存物品。
async fn market_list(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<MarketListInput>,
) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match market::list_item(&st.store, id, &input.assetid, input.receive_fen).await {
        Ok(outcome) => Json(serde_json::json!({
            "ok": true,
            "listingid": outcome.listingid,
            "note": outcome.note
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 撤下一条在售挂单。
async fn market_cancel(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<MarketCancelInput>,
) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match market::cancel(&st.store, id, &input.listingid).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 改价：撤旧挂新。
async fn market_reprice(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<MarketRepriceInput>,
) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match market::reprice(&st.store, id, &input.listingid, &input.assetid, input.receive_fen).await {
        Ok(listingid) => Json(serde_json::json!({ "ok": true, "listingid": listingid })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 最近一次 Steam 钱包余额快照（本地，不联网）。
async fn market_wallet(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match market::latest_wallet(&st.store, id) {
        Ok(w) => Json(serde_json::json!({ "ok": true, "wallet": w })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 读取 Steam 钱包余额并落一条快照。
async fn market_wallet_refresh(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match market::fetch_wallet(&st.store, id).await {
        Ok(w) => Json(serde_json::json!({ "ok": true, "wallet": w })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 本地成交流水（不联网）。`?limit=` 控制条数，默认 200。
async fn market_history(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Query(q): Query<MarketHistoryQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(200).clamp(1, 2000);
    match market::list_history(&st.store, id, limit) {
        Ok(items) => Json(serde_json::json!({ "ok": true, "items": items })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 从 Steam 拉成交流水并落库（翻页到没有更多，最多 100 页）。
async fn market_history_refresh(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match market::refresh_history(&st.store, id).await {
        Ok(res) => Json(serde_json::json!({ "ok": true, "result": res })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 列出收到的交易报价。
async fn trade_incoming(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match trade::list_incoming(&st.store, id).await {
        Ok(items) => Json(serde_json::json!({ "ok": true, "items": items })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 已从市场消失的挂单（本地记录；不代表一定成交）。
async fn market_gone(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match market::list_gone(&st.store, id) {
        Ok(items) => Json(serde_json::json!({ "ok": true, "items": items })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 可上架候选（库存里可市场交易、且未挂在市场的饰品，本地计算）。
async fn market_candidates(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match market::list_candidates(&st.store, id) {
        Ok(items) => Json(serde_json::json!({ "ok": true, "items": items })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 改价计划预览（只读：按库存快照里的 BUFF 价与底价本地判定）。
async fn market_plan(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match market::plan_reprices(&st.store, id) {
        Ok(plans) => Json(serde_json::json!({ "ok": true, "items": plans })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 按计划批量改价（逐条撤旧挂新，逐条回写结果）。
async fn market_apply(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<MarketApplyInput>,
) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    let assetids = input.assetids.as_deref();
    match market::apply_reprices(&st.store, id, assetids).await {
        Ok(result) => Json(serde_json::json!({
            "ok": true,
            "changed": result.changed,
            "skipped": result.skipped,
            "errors": result.errors,
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

// ===== 交易报价（L4）：发送 / 接受 / 手机确认 =====

#[derive(Debug, Deserialize)]
pub struct OfferSendInput {
    /// 对方 steamid64（17 位数字）。
    pub partner: String,
    /// 要送出的库存 assetid 列表。
    pub assetids: Vec<String>,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct OfferAcceptInput {
    pub tradeofferid: String,
    pub partner: String,
}

#[derive(Debug, Deserialize)]
pub struct ConfirmAcceptInput {
    /// 要批准的确认项 id；空列表会被后端拒绝（不提供"全批"默认路径）。
    #[serde(default)]
    pub ids: Vec<String>,
}

/// 发送交易报价（真实转移物品，前端必须二次确认）。
async fn trade_send_offer(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<OfferSendInput>,
) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match trade::send_offer(&st.store, id, &input.partner, &input.assetids, &input.message).await {
        Ok(tradeofferid) => Json(serde_json::json!({
            "ok": true,
            "tradeofferid": tradeofferid,
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 接受一条收到的交易报价。
async fn trade_accept_offer(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<OfferAcceptInput>,
) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match trade::accept_offer(&st.store, id, &input.tradeofferid, &input.partner).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 待确认动作列表（交易报价 / 市场上架等）。
async fn trade_confirmations(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match trade::list_confirmations(&st.store, id).await {
        Ok(items) => Json(serde_json::json!({ "ok": true, "items": items })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 批准指定的确认项。
async fn trade_accept_confirmations(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<ConfirmAcceptInput>,
) -> Response {
    if let Some(r) = market_guard(&st, id) {
        return r;
    }
    match trade::accept_confirmations(&st.store, id, &input.ids).await {
        Ok(n) => Json(serde_json::json!({ "ok": true, "accepted": n })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

async fn list_sell_orders(
    State(st): State<AppState>,
    Query(q): Query<SellOrderQuery>,
) -> Response {
    match bufforder::list_sell_orders(&st.store, q.account_id) {
        Ok(rows) => Json(serde_json::json!({ "ok": true, "items": rows })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 在售单改价计划预览（只读：逐条取公开现价并本地判定，不发起改价写请求）。
async fn plan_sell_orders(
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> Response {
    let cfg = read_strategy_config(&st.store);
    match bufforder::plan_sell_orders(&st.store, id, cfg.default_floor_fen).await {
        Ok(plans) => Json(serde_json::json!({ "ok": true, "items": plans })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, format!("改价计划生成失败: {e}")))
            .into_response(),
    }
}

/// 一键批量改价：仅对前端勾选、且计划判定为需改价的条目逐条改价，逐条回写结果。
/// 由用户在本机点按钮触发，后端不自动重跑。
async fn apply_sell_orders(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<ApplySellOrdersInput>,
) -> Response {
    match st.store.is_enabled(id) {
        Ok(false) => return (StatusCode::FORBIDDEN, msg(false, "account disabled")).into_response(),
        Ok(true) => {}
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
    if input.orders.is_empty() {
        return (StatusCode::BAD_REQUEST, msg(false, "未选择要改价的在售单")).into_response();
    }
    let results = bufforder::apply_sell_orders(&st.store, id, &input.orders).await;
    let ok_count = results.iter().filter(|r| r.ok).count();
    Json(serde_json::json!({
        "ok": true,
        "results": results,
        "ok_count": ok_count,
        "total": results.len(),
    }))
    .into_response()
}

/// 拉取指定账号的在架在售单并落库（只读前置，不发起改价 / 上架）。
async fn refresh_sell_orders(
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> Response {
    match st.store.is_enabled(id) {
        Ok(false) => return (StatusCode::FORBIDDEN, msg(false, "account disabled")).into_response(),
        Ok(true) => {}
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
    match bufforder::refresh_sell_orders(&st.store, id).await {
        Ok(count) => Json(serde_json::json!({
            "ok": true,
            "message": format!("已读取 {} 条在售单", count),
            "count": count,
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, format!("在售单读取失败: {e}")))
            .into_response(),
    }
}

/// 读取本地求购单快照（可选按账号过滤）。
async fn list_buy_orders(
    State(st): State<AppState>,
    Query(q): Query<BuyOrderQuery>,
) -> Response {
    match bufforder::list_buy_orders(&st.store, q.account_id) {
        Ok(rows) => Json(serde_json::json!({ "ok": true, "items": rows })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 求购单跟价计划预览（只读：逐条取公开求购现价并本地判定，不发起上架 / 改价写请求）。
async fn plan_buy_orders(
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> Response {
    let cfg = read_strategy_config(&st.store);
    match bufforder::plan_buy_orders(&st.store, id, cfg.default_ceiling_fen).await {
        Ok(plans) => Json(serde_json::json!({ "ok": true, "items": plans })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, format!("跟价计划生成失败: {e}")))
            .into_response(),
    }
}

/// 拉取指定账号的在挂求购单并落库（只读前置，不发起上架 / 求购写请求）。
async fn refresh_buy_orders(
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> Response {
    match st.store.is_enabled(id) {
        Ok(false) => return (StatusCode::FORBIDDEN, msg(false, "account disabled")).into_response(),
        Ok(true) => {}
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
    match bufforder::refresh_buy_orders(&st.store, id).await {
        Ok(count) => Json(serde_json::json!({
            "ok": true,
            "message": format!("已读取 {} 条求购单", count),
            "count": count,
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, format!("求购单读取失败: {e}")))
            .into_response(),
    }
}

/// 一键批量跟价（撤旧挂新）：仅对前端勾选、计划判定为需跟进的条目逐条撤旧挂新，
/// 逐条回写结果。由用户在本机点按钮触发，后端不自动重跑。
async fn apply_buy_orders(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<ApplyBuyOrdersInput>,
) -> Response {
    match st.store.is_enabled(id) {
        Ok(false) => return (StatusCode::FORBIDDEN, msg(false, "account disabled")).into_response(),
        Ok(true) => {}
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
    if input.orders.is_empty() {
        return (StatusCode::BAD_REQUEST, msg(false, "未选择要跟进的求购单")).into_response();
    }
    let cfg = read_strategy_config(&st.store);
    let results = bufforder::apply_buy_orders(&st.store, id, cfg.default_ceiling_fen, &input.orders).await;
    let ok_count = results.iter().filter(|r| r.ok).count();
    Json(serde_json::json!({
        "ok": true,
        "results": results,
        "ok_count": ok_count,
        "total": results.len(),
    }))
    .into_response()
}

/// 读取策略全局配置（全局默认底价 / 上限，本地保存）。
async fn get_strategy_config(State(st): State<AppState>) -> Response {
    let cfg = read_strategy_config(&st.store);
    Json(serde_json::json!({ "ok": true, "config": cfg })).into_response()
}

/// 保存策略全局配置。金额入参为元，后端换算为分落库；空 / 0 表示该侧不限。
async fn save_strategy_config(
    State(st): State<AppState>,
    Json(input): Json<StrategyConfigInput>,
) -> Response {
    if let Some(profile) = input.profile {
        let p = profile.trim().to_string();
        if let Err(e) = st.store.set_config(STRATEGY_PROFILE_KEY, &p) {
            return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response();
        }
    }
    if let Some(floor) = input.default_floor_yuan {
        let fen = svcbase::yuan_to_fen(floor.max(0.0));
        if let Err(e) = st.store.set_config(DEFAULT_FLOOR_KEY, &fen.to_string()) {
            return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response();
        }
    }
    if let Some(ceiling) = input.default_ceiling_yuan {
        let fen = svcbase::yuan_to_fen(ceiling.max(0.0));
        if let Err(e) = st.store.set_config(DEFAULT_CEILING_KEY, &fen.to_string()) {
            return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response();
        }
    }
    let cfg = read_strategy_config(&st.store);
    Json(serde_json::json!({ "ok": true, "config": cfg })).into_response()
}

/// 列出单件底价 / 上限覆盖。
async fn list_price_limits(State(st): State<AppState>) -> Response {
    match st.store.list_price_limits() {
        Ok(rows) => Json(serde_json::json!({ "ok": true, "items": rows })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 保存单件底价 / 上限覆盖；两侧都为 0 时清除该件覆盖（继承全局默认）。
async fn save_price_limit(
    State(st): State<AppState>,
    Json(input): Json<PriceLimitInput>,
) -> Response {
    let name = input.hashname.trim().to_string();
    if name.is_empty() {
        return (StatusCode::BAD_REQUEST, msg(false, "饰品名称为空")).into_response();
    }
    let floor = input
        .floor_yuan
        .map(|v| svcbase::yuan_to_fen(v.max(0.0)))
        .unwrap_or(0);
    let ceiling = input
        .ceiling_yuan
        .map(|v| svcbase::yuan_to_fen(v.max(0.0)))
        .unwrap_or(0);
    match st.store.set_price_limit(&name, floor, ceiling) {
        Ok(_) => Json(serde_json::json!({ "ok": true, "message": "单件限制已保存" })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 批量估价：逐个扫描缓存饰品的 Steam 公开盘口，回填美元价到本地库。
/// 顺序执行并在饰品之间节流，避免连打 Steam；价格为美元美分，人民币换算待中心。
async fn price_all_inventory(
    State(st): State<AppState>,
    Json(input): Json<PriceAllInput>,
) -> Response {
    // 同一时刻只允许一批估价进行中，避免重复打 Steam。
    {
        let prog = st.price_progress.lock().unwrap();
        if prog.running {
            return (StatusCode::CONFLICT, msg(false, "batch pricing already running")).into_response();
        }
    }

    let summaries = match st.store.inventory_summaries() {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    };

    let proxy_used = proxy::describe(&proxy::resolve(&st.store).await);

    // 先汇总待扫描清单（名称非空），便于前端显示总数与进度。
    let mut work: Vec<(i64, i64, InventoryItem)> = Vec::new();
    for s in summaries {
        if let Some(target) = input.account_id {
            if target != s.account_id {
                continue;
            }
        }
        let items = match st.store.inventory_items(s.account_id) {
            Ok(v) => v,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
        };
        for item in items {
            if item.market_name.trim().is_empty() {
                continue;
            }
            // 不可上架（徽章 / 涂鸦 / 音乐包等）没有出售意义，扫价纯浪费两次请求（Steam + BUFF），直接跳过。
            if !item.marketable {
                continue;
            }
            work.push((s.account_id, s.appid, item));
        }
    }
    let total = work.len();
    let global_config = read_strategy_config(&st.store);

    {
        let mut prog = st.price_progress.lock().unwrap();
        *prog = PriceProgress {
            running: true,
            finished: false,
            account_id: input.account_id.unwrap_or(0),
            total,
            scanned: 0,
            priced: 0,
            failed: 0,
            current: String::new(),
            proxy_used: proxy_used.clone(),
            total_sell_usd_fen: 0,
            total_sell_cny_fen: 0,
        };
    }

    let mut scanned = 0usize;
    let mut priced = 0usize;
    let mut failed = 0usize;
    let mut total_sell_fen = 0i64;
    let mut total_sell_cny_fen = 0i64;
    let mut per_account = Vec::new();
    let mut item_reports = Vec::new();
    let mut center_reports: Vec<CenterReport> = Vec::new();
    let mut acct_counters: Vec<(i64, usize, usize)> = Vec::new();

    for (account_id, appid, item) in work {
        if scanned > 0 {
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        let name = item.market_name.trim().to_string();

        {
            let mut prog = st.price_progress.lock().unwrap();
            prog.current = name.clone();
        }
        scanned += 1;

        let mut acct_priced = 0usize;
        let mut acct_failed = 0usize;
        let mut steamsell = 0i64;
        let mut steambuy = 0i64;
        let mut steambuynum = 0i64;
        let mut steamsellnum = 0i64;
        let steamsell_cny = 0i64;
        let mut steam_err = String::new();
        match scansteam::lookup_bulk(&st.store, &name, appid).await {
            Ok(outcome) => {
                let q = outcome.quote;
                // Persist the daily snapshot the same way the single lookup does.
                let _ = st.store.save_price_history(&name, &q);
                steamsell = q.steamsell;
                steambuy = q.steambuy;
                steambuynum = q.steambuynum;
                steamsellnum = q.steamsellnum;
                if q.steamsell > 0 {
                    priced += 1;
                    acct_priced += 1;
                    total_sell_fen += q.steamsell * item.amount;
                } else {
                    failed += 1;
                    acct_failed += 1;
                    steam_err = "无有效盘口价".to_string();
                }
            }
            Err(diag) => {
                failed += 1;
                acct_failed += 1;
                steam_err = diag;
            }
        }

        // Steam 中国区精确人民币价（`priceoverview?currency=23`）**不在批量估价里查**：
        // 该端点对同一出口 IP 限流极严（实测 25 件连打即全部 429），批量场景必然打爆。
        // 批量改为「美元美分 × 汇率」估算（见 strategy::DEFAULT_USD_RATE 的校准注释），
        // 精确人民币价只在单件查询（`/api/pricing/orderbook`）和上架前核价时取一次。
        let cny_err = String::new();

        // 盘口价与人民币价都取齐再落库，避免分两次写同一行。
        let _ = st.store.apply_item_price(
            account_id,
            appid,
            &item.assetid,
            steamsell,
            steambuy,
            steambuynum,
            steamsellnum,
            steamsell_cny,
        );
        if steamsell_cny > 0 {
            total_sell_cny_fen += steamsell_cny * item.amount;
        }

        // BUFF 公开行情（独立容错）：失败不影响 Steam 估价，也不计入失败计数；
        // 成功才回填，失败时保留上次 BUFF 值。
        let mut buffsell = 0i64;
        let mut buffbuy = 0i64;
        let mut buffsellnum = 0i64;
        let mut buffbuynum = 0i64;
        if let Ok(bq) = buffscan::lookup_by_name(&st.store, &name, appid).await {
            let _ = st.store.apply_buff_quote(
                account_id,
                appid,
                &item.assetid,
                bq.sellprice_fen,
                bq.buyprice_fen,
                bq.sellnum,
                bq.buynum,
            );
            // 落 BUFF 当日历史（对齐 buff_item_history，一件每天一行，累积当天极值）。
            let _ = st.store.save_buff_history(
                appid,
                &name,
                bq.buffid,
                bq.sellprice_fen,
                bq.buyprice_fen,
                bq.sellnum,
                bq.buynum,
                bq.steam_price_cny_fen,
            );
            buffsell = bq.sellprice_fen;
            buffbuy = bq.buyprice_fen;
            buffsellnum = bq.sellnum;
            buffbuynum = bq.buynum;
        }

        // 本地快照缓存兜底：本轮扫描未取到价时，用中心快照已落本地的现价补打底；
        // 不覆盖扫描成功值，也不把缓存价计入本轮扫描成功计数。
        let cached = price::lookup(&st.store, &name).ok().flatten();
        if let Some(c) = &cached {
            if steamsell == 0 && steambuy == 0 && (c.steamsellmax > 0 || c.steambuymax > 0) {
                steamsell = c.steamsellmax;
                steambuy = c.steambuymax;
                let _ = st.store.apply_item_price(
                    account_id,
                    appid,
                    &item.assetid,
                    steamsell,
                    steambuy,
                    0,
                    0,
                    steamsell_cny,
                );
            }
            if buffsell == 0 && buffbuy == 0 && (c.sellprice > 0 || c.buyprice > 0) {
                buffsell = c.sellprice;
                buffbuy = c.buyprice;
                buffsellnum = c.sellnum;
                buffbuynum = c.buynum;
                let _ = st.store.apply_buff_quote(
                    account_id,
                    appid,
                    &item.assetid,
                    buffsell,
                    buffbuy,
                    buffsellnum,
                    buffbuynum,
                );
            }
        }

        // 本地策略决策：行情已取齐，纯本地计算，零额外网络请求；结果落本地决策表。
        let rate = resolve_usd_rate(&st.store);
        let quote = Quote {
            hashname: name.clone(),
            steamsell,
            steamsell_cny,
            steambuy,
            steambuynum,
            steamsellnum,
            buffsell,
            buffbuy,
            buff_sell_num: buffsellnum,
            buff_buy_num: buffbuynum,
            buyrmb: 0,
        };
        let limits = resolve_price_limits(&st.store, &name, &global_config);
        let result = strategy::decide_with_limits(&quote, rate, limits);
        persist_strategy(&st.store, &result);

        item_reports.push(serde_json::json!({
            "assetid": item.assetid,
            "name": name,
            "steamsell": steamsell,
            "steambuy": steambuy,
            "buffsell": buffsell,
            "buffbuy": buffbuy,
            "buffsellnum": buffsellnum,
            "buffbuynum": buffbuynum,
            "steamsell_cny": steamsell_cny,
            "error": steam_err,
            "cny_error": cny_err,
        }));

        // 收集有效公开行情（至少一侧有价），循环结束后批量上报中心；纯 0 不上传。
        if steamsell > 0 || steambuy > 0 || buffsell > 0 || buffbuy > 0 {
            center_reports.push(CenterReport {
                hashname: name,
                gameid: appid,
                steamsell,
                steambuy,
                sellprice_fen: buffsell,
                buffbuy_fen: buffbuy,
                buff_sell_num: buffsellnum,
                buff_buy_num: buffbuynum,
            });
        }

        if let Some(slot) = acct_counters.iter_mut().find(|(id, _, _)| *id == account_id) {
            slot.1 += acct_priced;
            slot.2 += acct_failed;
        } else {
            acct_counters.push((account_id, acct_priced, acct_failed));
        }

        {
            let mut prog = st.price_progress.lock().unwrap();
            prog.scanned = scanned;
            prog.priced = priced;
            prog.failed = failed;
            prog.total_sell_usd_fen = total_sell_fen;
        prog.total_sell_cny_fen = total_sell_cny_fen;
            prog.total_sell_cny_fen = total_sell_cny_fen;
        }
    }

    for (account_id, ap, af) in &acct_counters {
        per_account.push(serde_json::json!({
            "account_id": account_id,
            "priced": ap,
            "failed": af,
        }));
    }

    {
        let mut prog = st.price_progress.lock().unwrap();
        prog.running = false;
        prog.finished = true;
        prog.current = String::new();
        prog.scanned = scanned;
        prog.priced = priced;
        prog.failed = failed;
        prog.total_sell_usd_fen = total_sell_fen;
    }

    // 批量估价结束后，把有效公开行情上报中心（失败不阻塞本地结果，仅记录汇总）。
    let center_outcome = center::upload(&st.store, &center_reports).await;

    Json(serde_json::json!({
        "ok": true,
        "scanned": scanned,
        "priced": priced,
        "failed": failed,
        "proxy_used": proxy_used,
        "total_sell_usd_fen": total_sell_fen,
        "total_sell_cny_fen": total_sell_cny_fen,
        "accounts": per_account,
        "items": item_reports,
        "center_upload": center_outcome,
    }))
    .into_response()
}

/// 批量估价实时进度（前端轮询：当前扫描到哪一件、已估价/失败计数）。
async fn price_all_status(State(st): State<AppState>) -> Response {
    let prog = st.price_progress.lock().unwrap().clone();
    Json(prog).into_response()
}

/// Show salt metadata only (source + length), never the value itself.
async fn get_salt(State(st): State<AppState>) -> Response {
    match salt_view(&st.store) {
        Ok(view) => Json(view).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// Save (or clear) the user's private salt locally. Nothing is uploaded.
async fn set_salt(State(st): State<AppState>, Json(input): Json<SaltInput>) -> Response {
    match set_custom_salt(&st.store, &input.salt) {
        Ok(_) => {
            let body = serde_json::json!({
                "ok": true,
                "message": if input.salt.is_empty() {
                    "custom salt cleared; will derive a default from the first account"
                } else {
                    "salt saved locally"
                },
            });
            Json(body).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// Read the saved UI language preference (empty if never set; client then follows browser).
async fn get_lang(State(st): State<AppState>) -> Response {
    match st.store.get_config(LANG_CONFIG_KEY) {
        Ok(lang) => Json(serde_json::json!({ "lang": lang.unwrap_or_default() })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// Persist the UI language preference locally (never uploaded).
async fn set_lang(State(st): State<AppState>, Json(input): Json<LangInput>) -> Response {
    if input.lang != "en" && input.lang != "zh" {
        return (StatusCode::BAD_REQUEST, msg(false, "unsupported language")).into_response();
    }
    match st.store.set_config(LANG_CONFIG_KEY, &input.lang) {
        Ok(_) => Json(serde_json::json!({ "ok": true, "lang": input.lang })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// Look up one item's Steam public orderbook locally (anonymous, USD cents).
///
/// 同时尝试取 Steam 中国区精确人民币最低价（`priceoverview?currency=23`）：
/// 该接口对同一出口 IP 限流很严（实测连打 30 次即 429），只能用于单品，
/// 不能用在批量估价里。取不到只影响精确度，不影响本次查询成功。
async fn orderbook_lookup(
    State(st): State<AppState>,
    Query(params): Query<OrderbookQuery>,
) -> Response {
    let appid = params.appid.unwrap_or(scansteam::DEFAULT_APPID);
    match scansteam::lookup(&st.store, &params.market_hash_name, appid).await {
        Ok(outcome) => {
            // Persist the snapshot to the local daily history (trend later). Save failure
            // must not invalidate the successful lookup.
            let _ = st
                .store
                .save_price_history(params.market_hash_name.trim(), &outcome.quote);
            let cny = scansteam::lookup_cny(&st.store, &params.market_hash_name, appid, 1)
                .await
                .map(|(p, _)| p)
                .unwrap_or_default();
            let mut body = serde_json::to_value(&outcome).unwrap_or_default();
            if let Some(obj) = body.as_object_mut() {
                obj.insert(
                    "steamsell_cny_fen".to_string(),
                    serde_json::json!(cny.lowest_fen),
                );
                obj.insert(
                    "steamsell_cny_median_fen".to_string(),
                    serde_json::json!(cny.median_fen),
                );
                obj.insert("cny_volume".to_string(), serde_json::json!(cny.volume));
            }
            Json(body).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// Look up one item's BUFF public quote by name (anonymous, no Cookie; CNY fen).
/// The BUFF id comes from the local dictionary; the cookie-based search endpoint is not used.
async fn buff_lookup(
    State(st): State<AppState>,
    Query(params): Query<OrderbookQuery>,
) -> Response {
    let appid = params.appid.unwrap_or(scansteam::DEFAULT_APPID);
    match buffscan::lookup_by_name(&st.store, &params.market_hash_name, appid).await {
        Ok(quote) => {
            let _ = st.store.save_buff_history(
                appid,
                params.market_hash_name.trim(),
                quote.buffid,
                quote.sellprice_fen,
                quote.buyprice_fen,
                quote.sellnum,
                quote.buynum,
                quote.steam_price_cny_fen,
            );
            Json(quote).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// Recent daily price history for one item (newest first).
async fn pricing_history(
    State(st): State<AppState>,
    Query(params): Query<HistoryQuery>,
) -> Response {
    let days = params.days.unwrap_or(30).clamp(1, 365);
    match st.store.price_history(params.market_hash_name.trim(), days) {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 本地字典状态（条数、覆盖、版本），不发网络请求。
async fn dict_status(State(st): State<AppState>) -> Response {
    match dict::status(&st.store) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 拉取中心字典快照并落本地库；已是最新则跳过。
async fn dict_sync(State(st): State<AppState>, Json(input): Json<DictSyncInput>) -> Response {
    let force = input.force.unwrap_or(false);
    match dict::sync(&st.store, force).await {
        Ok(out) => Json(out).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// 按市场标准名查 BUFF 商品 id（无映射返回 null）。
async fn dict_lookup(State(st): State<AppState>, Query(params): Query<OrderbookQuery>) -> Response {
    match dict::lookup_buffid(&st.store, &params.market_hash_name) {
        Ok(buffid) => Json(serde_json::json!({
            "marketHashName": params.market_hash_name,
            "buffid": buffid,
        }))
        .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// List every registered module with its enabled flag, dependencies and gaps.
async fn list_modules(State(st): State<AppState>) -> Response {
    match modules::list_modules(&st.store) {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// Enable one module. Blocked when a dependency is off.
async fn enable_module(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match modules::enable_module(&st.store, &id) {
        Ok(outcome) => module_response(outcome),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// Disable one module; dependents that lose a dependency are disabled too.
async fn disable_module(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match modules::disable_module(&st.store, &id) {
        Ok(outcome) => module_response(outcome),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

fn module_response(outcome: ModuleChangeOutcome) -> Response {
    let status = if outcome.ok {
        StatusCode::OK
    } else {
        StatusCode::PRECONDITION_FAILED
    };
    (status, Json(serde_json::to_value(&outcome).unwrap_or_else(|_| serde_json::json!({}))))
        .into_response()
}

/// Show the saved proxy settings, detected candidates and which one is currently active.
/// Detection is fast (short concurrent local-port probes) and read-only.
async fn get_proxy(State(st): State<AppState>) -> Response {
    Json(proxy::view(&st.store).await).into_response()
}

/// Save (or clear) the proxy URL and mode locally. Nothing is uploaded.
async fn set_proxy(State(st): State<AppState>, Json(input): Json<ProxyInput>) -> Response {
    let url = input.proxy.trim().to_string();
    let mode = match input.mode.as_deref() {
        Some(m) => ProxyMode::parse(m),
        None => {
            if url.is_empty() {
                ProxyMode::Auto
            } else {
                ProxyMode::Manual
            }
        }
    };

    if !url.is_empty() {
        if let Err(e) = proxy::validate_url(&url) {
            return (StatusCode::BAD_REQUEST, msg(false, e)).into_response();
        }
    }
    if mode == ProxyMode::Manual && url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            msg(false, "manual mode needs a proxy URL"),
        )
            .into_response();
    }

    if let Err(e) = proxy::save_mode(&st.store, mode) {
        return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response();
    }
    // Keep the saved URL even in `off` mode so switching back to manual is instant.
    if mode != ProxyMode::Off {
        if let Err(e) = st.store.set_config(proxy::PROXY_URL_KEY, &url) {
            return (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response();
        }
    }

    let message = match mode {
        ProxyMode::Auto => "auto proxy mode: detecting and using an available proxy",
        ProxyMode::Manual => "manual proxy saved locally",
        ProxyMode::Off => "proxy disabled: Steam connections will go direct",
    };
    let mut body = serde_json::to_value(proxy::view(&st.store).await)
        .unwrap_or_else(|_| serde_json::json!({}));
    body["ok"] = serde_json::json!(true);
    body["message"] = serde_json::json!(message);
    Json(body).into_response()
}

/// 本地价格快照缓存状态（条数、版本），不发网络请求。
async fn price_status(State(st): State<AppState>) -> Response {
    match price::status(&st.store) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, msg(false, e)).into_response(),
    }
}

/// 拉取中心全量价格快照并落本地 basic 缓存；已是最新则跳过。
async fn price_sync(State(st): State<AppState>, Json(input): Json<DictSyncInput>) -> Response {
    let force = input.force.unwrap_or(false);
    match price::sync(&st.store, force).await {
        Ok(out) => Json(out).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}

/// Compare the running EXE with the published GitHub release asset digest.
async fn check_update(State(st): State<AppState>) -> Response {
    let resolved = proxy::resolve_for_login(&st.store).await;
    match update::check(&resolved).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            msg(false, format!("update check failed: {}", e)),
        )
            .into_response(),
    }
}

/// Download and install the published Steamtop.exe, then restart the client.
async fn install_update(State(st): State<AppState>) -> Response {
    let resolved = proxy::resolve_for_login(&st.store).await;
    match update::install(&resolved).await {
        Ok(message) => msg(true, message).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, e)).into_response(),
    }
}
