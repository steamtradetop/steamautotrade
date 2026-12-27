//! session: Steam 写操作（市场挂单 / 报价）需要的 `sessionid` 补齐。
//!
//! 为什么单独一层：开源登录流程只产 `steamLoginSecure`，没有 `sessionid`。
//! 读操作（库存、盘口）不需要它；一旦写操作（上架、撤单、改价、发报价、确认）
//! 缺 `sessionid` 或请求值不等于 cookie 值，Steam 会返回 `rejected: Session mismatch`。
//! 这条链是实测出来的，市场与报价两条写链共用同一套补齐逻辑，避免各修一遍。

use crate::proxy::ResolvedProxy;
use crate::store::LocalAccountStore;

/// 从 cookie 串里取真正存在的 `sessionid` 段。
///
/// 刻意不用 kit 的 `kit_sessionid_from_cookie`：那个在缺 sessionid 时会回退成
/// `steamLoginSecure`，拿它当 sessionid 发给 Steam 会被判 `Session mismatch`。
pub(crate) fn cookie_sessionid(cookie: &str) -> Option<String> {
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("sessionid=") {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 把 `sessionid` 合并进 cookie 串（已有则替换，没有则追加）。
pub(crate) fn merge_sessionid(cookie: &str, sessionid: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    for part in cookie.split(';') {
        let part = part.trim();
        if part.is_empty() || part.starts_with("sessionid=") {
            continue;
        }
        kept.push(part.to_string());
    }
    kept.push(format!("sessionid={sessionid}"));
    kept.join("; ")
}

/// 本地生成的 sessionid（Steam 只校验「表单值 == cookie 值」，不要求与登录会话绑定）。
/// 用时间 + 进程号拼 32 位 hex，不做密码学用途。
pub(crate) fn random_session_id() -> String {
    use std::hash::{Hash, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    nanos.hash(&mut h);
    std::process::id().hash(&mut h);
    let a = h.finish();
    a.hash(&mut h);
    nanos.hash(&mut h);
    let b = h.finish();
    format!("{a:016x}{b:016x}")
}

/// 补齐写操作需要的 `sessionid`，返回（可能更新过的 cookie, sessionid）。
///
/// 顺序：
/// 1. cookie 里已有 → 直接用；
/// 2. 没有 → 用当前 cookie 访问社区首页，从 `Set-Cookie` 抓真实 sessionid，合并后回写本地库；
/// 3. Steam 没下发（已登录态复用等）→ 本地生成一个并写进 cookie，保证「请求值 == cookie 值」。
pub(crate) async fn ensure_session_id(
    store: &LocalAccountStore,
    account_id: i64,
    cookie: &str,
    resolved: &ResolvedProxy,
) -> Result<(String, String), String> {
    if let Some(v) = cookie_sessionid(cookie) {
        return Ok((cookie.to_string(), v));
    }
    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Steamtop");
    builder = match resolved {
        ResolvedProxy::Direct => builder.no_proxy(),
        ResolvedProxy::Use(url) => builder
            .proxy(reqwest::Proxy::all(url).map_err(|e| format!("代理地址非法 {url}: {e}"))?),
    };
    let client = builder
        .build()
        .map_err(|e| format!("HTTP 客户端初始化失败: {e}"))?;
    let mut cookie_out = cookie.to_string();
    if let Ok(resp) = client
        .get("https://steamcommunity.com/")
        .header("Cookie", cookie)
        .send()
        .await
    {
        for raw in resp.headers().get_all("set-cookie") {
            let Ok(text) = raw.to_str() else { continue };
            let Some(first) = text.split(';').next() else {
                continue;
            };
            let Some(v) = first.trim().strip_prefix("sessionid=") else {
                continue;
            };
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            cookie_out = merge_sessionid(&cookie_out, v);
            let _ = store.update_steam_cookie(account_id, &cookie_out);
            return Ok((cookie_out, v.to_string()));
        }
    }
    let v = random_session_id();
    cookie_out = merge_sessionid(&cookie_out, &v);
    store.update_steam_cookie(account_id, &cookie_out)?;
    Ok((cookie_out, v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_sessionid_ignores_steam_login_secure() {
        assert_eq!(cookie_sessionid("steamLoginSecure=7656%7C%7Ctok"), None);
        assert_eq!(
            cookie_sessionid("steamLoginSecure=a; sessionid=xyz"),
            Some("xyz".into())
        );
        assert_eq!(cookie_sessionid("sessionid="), None);
        assert_eq!(cookie_sessionid(""), None);
    }

    #[test]
    fn merge_sessionid_replaces_and_appends() {
        assert_eq!(
            merge_sessionid("steamLoginSecure=abc", "xyz"),
            "steamLoginSecure=abc; sessionid=xyz"
        );
        assert_eq!(
            merge_sessionid("steamLoginSecure=abc; sessionid=old", "new"),
            "steamLoginSecure=abc; sessionid=new"
        );
        // 合并后必须能被 cookie_sessionid 读回来，保证「请求值 == cookie 值」。
        let merged = merge_sessionid("steamLoginSecure=abc", "deadbeef");
        assert_eq!(cookie_sessionid(&merged), Some("deadbeef".into()));
    }

    #[test]
    fn random_session_id_is_32_hex() {
        let v = random_session_id();
        assert_eq!(v.len(), 32);
        assert!(v.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(v, random_session_id());
    }
}
