//! Network proxy discovery and preference for the local client.
//!
//! The login algorithm itself only accepts an optional proxy URL; deciding *which* proxy
//! to use is a local-client concern, so it lives here. Three modes are supported:
//!
//! - `auto` (default): prefer the last proxy that produced a successful login (if it is
//!   still reachable), otherwise detect the Windows system proxy and common local proxy
//!   ports (Clash / V2Ray / Shadowsocks). Environment variables are deliberately ignored.
//! - `manual`: use the proxy URL the user saved in SQLite.
//! - `off`: ignore all proxies and connect directly.
//!
//! Detection is read-only. Nothing is uploaded; preferences are stored in `Steamtop.db`.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::store::LocalAccountStore;

/// Config key for the saved mode (`auto` / `manual` / `off`).
pub const PROXY_MODE_KEY: &str = "proxy_mode";
/// Config key for the user-supplied proxy URL (kept from the first proxy release).
pub const PROXY_URL_KEY: &str = "network_proxy";
/// Config key for the proxy that last completed a login successfully.
pub const PROXY_LAST_WORKING_KEY: &str = "proxy_last_working";

const CONNECT_TIMEOUT: Duration = Duration::from_millis(450);

/// Proxy selection strategy saved locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyMode {
    Auto,
    Manual,
    Off,
}

impl ProxyMode {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "manual" => ProxyMode::Manual,
            "off" => ProxyMode::Off,
            _ => ProxyMode::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ProxyMode::Auto => "auto",
            ProxyMode::Manual => "manual",
            ProxyMode::Off => "off",
        }
    }
}

/// One discovered proxy, exposed to the Web UI (no credentials are invented here).
#[derive(Debug, Clone, Serialize)]
pub struct ProxyCandidate {
    /// Ready-to-use URL, e.g. `http://127.0.0.1:7890`.
    pub url: String,
    /// Human-readable origin, e.g. `Windows system`, `local port 7890`.
    pub source: String,
    /// Machine-readable origin: `env`, `system` or `local`.
    pub source_kind: &'static str,
}

/// What the UI shows for the proxy section.
#[derive(Debug, Clone, Serialize)]
pub struct ProxyView {
    pub mode: &'static str,
    /// Saved manual URL (empty if none).
    pub proxy: String,
    pub detected: Vec<ProxyCandidate>,
    /// Best auto-detected URL, empty if nothing was found.
    pub recommended: String,
    /// Proxy that will actually be used for login; empty means system/env or direct.
    pub active: String,
    /// Proxy from the last successful login, preferred by auto mode while still reachable.
    pub last_working: String,
}

/// Resolved choice passed to the login algorithm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedProxy {
    /// Force this proxy URL.
    Use(String),
    /// Explicitly disable every proxy, including system/env ones.
    Direct,
}

/// Read the saved proxy mode; anything unknown falls back to auto.
pub fn load_mode(store: &LocalAccountStore) -> ProxyMode {
    store
        .get_config(PROXY_MODE_KEY)
        .ok()
        .flatten()
        .map(|v| ProxyMode::parse(&v))
        .unwrap_or(ProxyMode::Auto)
}

/// Persist the proxy mode locally.
pub fn save_mode(store: &LocalAccountStore, mode: ProxyMode) -> Result<(), String> {
    store.set_config(PROXY_MODE_KEY, mode.as_str())
}

/// Read the saved manual proxy URL (empty if unset).
pub fn saved_url(store: &LocalAccountStore) -> String {
    store
        .get_config(PROXY_URL_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Read the proxy that last completed a login successfully.
pub fn last_working(store: &LocalAccountStore) -> String {
    store
        .get_config(PROXY_LAST_WORKING_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Remember which proxy worked, or clear it when proxying was disabled / not explicit.
/// Called only after a successful login, so a dead proxy is never promoted to "last working".
pub fn remember_success(store: &LocalAccountStore, resolved: &ResolvedProxy) {
    match resolved {
        ResolvedProxy::Use(url) => {
            let _ = store.set_config(PROXY_LAST_WORKING_KEY, url);
        }
        ResolvedProxy::Direct => {
            let _ = store.remove_config(PROXY_LAST_WORKING_KEY);
        }
    }
}

/// Basic validation at save time; the HTTP client validates again when it is built.
pub fn validate_url(url: &str) -> Result<(), String> {
    const SCHEMES: [&str; 4] = ["http://", "https://", "socks5://", "socks5h://"];
    let lower = url.to_ascii_lowercase();
    let ok = SCHEMES.iter().any(|scheme| {
        lower.starts_with(scheme)
            && lower[scheme.len()..].split('/').next().map(|h| !h.is_empty()).unwrap_or(false)
    });
    if ok {
        Ok(())
    } else {
        Err("invalid proxy URL (use http://, https://, socks5:// or socks5h:// with a host)".into())
    }
}

/// Normalize a registry value into a proxy URL. Env vars are not read.
#[cfg(target_os = "windows")]
fn normalize_url(raw: &str) -> Option<String> {
    let v = raw.trim().trim_matches('"').trim();
    if v.is_empty() {
        return None;
    }
    if v.to_ascii_lowercase().contains("://") {
        Some(v.to_string())
    } else if v.split_once(':').map(|(_, port)| port.parse::<u16>().is_ok()).unwrap_or(false) {
        // A bare `host:port` from Windows registry / env vars is an HTTP proxy by convention.
        Some(format!("http://{}", v))
    } else {
        None
    }
}

/// Read the WinINET proxy from the registry without flashing a console window.
#[cfg(target_os = "windows")]
fn windows_system_proxy() -> Option<String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    fn query(name: &str) -> Option<String> {
        let out = std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
                "/v",
                name,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        // `reg query` prints e.g. `    ProxyServer    REG_SZ    http=host:port;https=host:port`.
        text.lines().find_map(|line| {
            let mut parts = line.split_whitespace();
            while let Some(part) = parts.next() {
                if part.starts_with("REG_") {
                    return parts
                        .next()
                        .map(|v| v.trim_matches('"').to_string())
                        .filter(|v| !v.is_empty());
                }
            }
            None
        })
    }

    // REG_DWORD is printed as 0x1 when enabled.
    match query("ProxyEnable").as_deref() {
        Some("1") | Some("0x1") => {}
        _ => return None,
    }
    let raw = query("ProxyServer")?;
    // Windows often stores `http=host:port;https=host:port`; prefer the HTTPS entry.
    let pick = raw
        .split(';')
        .find_map(|part| part.strip_prefix("https="))
        .or_else(|| raw.split(';').find_map(|part| part.strip_prefix("http=")))
        .unwrap_or(&raw);
    normalize_url(pick)
}

#[cfg(not(target_os = "windows"))]
fn windows_system_proxy() -> Option<String> {
    None
}

/// Common local proxy ports. `probe_scheme` is tried first, then the alternate scheme,
/// because some clients expose the same port as either HTTP or SOCKS5.
const LOCAL_PORTS: &[(u16, &str, &str)] = &[
    (7890, "http", "socks5"),   // Clash / Mihomo default mixed port
    (7891, "http", "socks5"),
    (7892, "http", "socks5"),
    (7897, "http", "socks5"),   // Clash Verge mixed port
    (1080, "socks5", "http"),   // Shadowsocks / V2Ray default
    (1081, "socks5", "http"),
    (10808, "http", "socks5"),  // V2RayN HTTP
    (10809, "socks5", "http"),  // V2RayN SOCKS
    // 8080 故意不在探测列表：它是普通 Web 后台 / 开发服务器最常用的端口（caddy、nginx、
    // Tomcat 等），并非典型代理端口；探测会把返回的 HTTP 响应误判成 HTTP 代理。
    (8888, "http", "socks5"),
    (8118, "http", "socks5"),   // Privoxy
    (3128, "http", "socks5"),   // Squid
];

async fn probe_http(addr: SocketAddr) -> bool {
    let mut stream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
        Ok(Ok(s)) => s,
        _ => return false,
    };
    let request = b"GET http://api.steampowered.com/ HTTP/1.1\r\nHost: api.steampowered.com\r\nProxy-Connection: Close\r\n\r\n";
    if timeout(CONNECT_TIMEOUT, stream.write_all(request)).await.is_err() {
        return false;
    }
    let mut buf = [0u8; 16];
    match timeout(CONNECT_TIMEOUT, stream.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => buf[..n].starts_with(b"HTTP/"),
        _ => false,
    }
}

async fn probe_socks5(addr: SocketAddr) -> bool {
    let mut stream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
        Ok(Ok(s)) => s,
        _ => return false,
    };
    if timeout(CONNECT_TIMEOUT, stream.write_all(&[0x05, 0x01, 0x00])).await.is_err() {
        return false;
    }
    let mut buf = [0u8; 2];
    match timeout(CONNECT_TIMEOUT, stream.read_exact(&mut buf)).await {
        Ok(Ok(_)) => buf == [0x05, 0x00],
        _ => false,
    }
}

/// Extract (scheme, host, port) from a saved proxy URL, ignoring credentials in the URL.
fn proxy_target(url: &str) -> Option<(String, String, u16)> {
    let lower = url.to_ascii_lowercase();
    let (scheme, rest) = lower.split_once("://")?;
    if !matches!(scheme, "http" | "https" | "socks5" | "socks5h") {
        return None;
    }
    let authority = rest.split('/').next()?.rsplit('@').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    if host.is_empty() {
        return None;
    }
    Some((scheme.to_string(), host.to_string(), port.parse().ok()?))
}

/// Check whether a previously working proxy is still reachable. Uses the same short
/// protocol handshake as local-port detection, so a switched-off proxy is detected fast.
async fn verify_proxy_url(url: &str) -> bool {
    let Some((scheme, host, port)) = proxy_target(url) else {
        return false;
    };
    let addrs = match timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host.as_str(), port))).await {
        Ok(Ok(iter)) => iter.collect::<Vec<_>>(),
        _ => return false,
    };
    for addr in addrs.into_iter().take(3) {
        let ok = if scheme.starts_with("socks5") {
            probe_socks5(addr).await
        } else {
            probe_http(addr).await
        };
        if ok {
            return true;
        }
    }
    false
}

async fn probe(port: u16, first: &str, second: &str) -> Option<(String, String)> {
    let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port);
    for scheme in [first, second] {
        let ok = if scheme == "socks5" {
            probe_socks5(addr).await
        } else {
            probe_http(addr).await
        };
        if ok {
            return Some((format!("{}://127.0.0.1:{}", scheme, port), format!("local port {}", port)));
        }
    }
    None
}

/// Discover usable proxies. Fast: local ports are probed concurrently with a short timeout.
pub async fn detect() -> Vec<ProxyCandidate> {
    // Environment variables are intentionally NOT consulted: users switch proxies locally,
    // and a stale HTTP_PROXY/HTTPS_PROXY must never take over the client.
    let mut out: Vec<ProxyCandidate> = Vec::new();

    if let Some(url) = windows_system_proxy() {
        if !out.iter().any(|c| c.url == url) {
            out.push(ProxyCandidate {
                url,
                source: "Windows system".to_string(),
                source_kind: "system",
            });
        }
    }

    let mut probes = Vec::new();
    for (port, first, second) in LOCAL_PORTS {
        probes.push(tokio::spawn(async move { probe(*port, first, second).await }));
    }
    for task in probes {
        if let Ok(Some((url, source))) = task.await {
            if !out.iter().any(|c| c.url == url) {
                out.push(ProxyCandidate { url, source, source_kind: "local" });
            }
        }
    }
    out
}

/// Build the view shown by `/api/proxy`.
pub async fn view(store: &LocalAccountStore) -> ProxyView {
    let mode = load_mode(store);
    let proxy = saved_url(store);
    let last = last_working(store);
    let detected = detect().await;
    let recommended = detected.first().map(|c| c.url.clone()).unwrap_or_default();

    // Auto mode prefers a still-reachable proxy from the last successful login.
    let auto_choice = if !last.is_empty() && verify_proxy_url(&last).await {
        last.clone()
    } else {
        recommended.clone()
    };

    let active = match mode {
        ProxyMode::Off => String::new(),
        ProxyMode::Manual => {
            if proxy.is_empty() { auto_choice.clone() } else { proxy.clone() }
        }
        ProxyMode::Auto => auto_choice,
    };

    ProxyView {
        mode: mode.as_str(),
        proxy,
        detected,
        recommended,
        active,
        last_working: last,
    }
}

/// Auto selection: keep the last proxy that worked while it is still reachable,
/// otherwise re-scan and take the first available candidate.
async fn auto_choice(store: &LocalAccountStore) -> ResolvedProxy {
    let last = last_working(store);
    if !last.is_empty() && verify_proxy_url(&last).await {
        return ResolvedProxy::Use(last);
    }
    detect()
        .await
        .first()
        .map(|c| ResolvedProxy::Use(c.url.clone()))
        .unwrap_or(ResolvedProxy::Direct)
}

/// Decide which proxy the local client should use. Shared by login and inventory reads.
pub async fn resolve(store: &LocalAccountStore) -> ResolvedProxy {
    match load_mode(store) {
        ProxyMode::Off => ResolvedProxy::Direct,
        ProxyMode::Manual => {
            let url = saved_url(store);
            if url.is_empty() {
                // Manual mode with no URL behaves like auto rather than silently failing.
                auto_choice(store).await
            } else {
                ResolvedProxy::Use(url)
            }
        }
        ProxyMode::Auto => auto_choice(store).await,
    }
}

/// Backwards-compatible name used by the login flow.
pub async fn resolve_for_login(store: &LocalAccountStore) -> ResolvedProxy {
    resolve(store).await
}

/// Human-readable proxy label for diagnostics: `direct` or `proxy://host:port`
/// (credentials stripped). Shared by login and pricing so the active proxy is
/// visible in both flows.
pub fn describe(resolved: &ResolvedProxy) -> String {
    match resolved {
        ResolvedProxy::Direct => "direct".to_string(),
        ResolvedProxy::Use(url) => {
            let host = url.rsplit("://").next().unwrap_or(url);
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("proxy://{}", host)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parse_and_serialize() {
        assert_eq!(ProxyMode::parse("MANUAL"), ProxyMode::Manual);
        assert_eq!(ProxyMode::parse("off"), ProxyMode::Off);
        assert_eq!(ProxyMode::parse("whatever"), ProxyMode::Auto);
        assert_eq!(ProxyMode::Auto.as_str(), "auto");
    }

    #[test]
    fn validate_urls() {
        assert!(validate_url("http://127.0.0.1:7890").is_ok());
        assert!(validate_url("socks5://127.0.0.1:1080").is_ok());
        assert!(validate_url("127.0.0.1:7890").is_err());
        assert!(validate_url("http://").is_err());
    }

    #[test]
    fn parse_proxy_target_ignores_credentials() {
        assert_eq!(
            proxy_target("http://user:pass@127.0.0.1:7890"),
            Some(("http".into(), "127.0.0.1".into(), 7890))
        );
        assert_eq!(
            proxy_target("socks5://proxy.example.com:1080"),
            Some(("socks5".into(), "proxy.example.com".into(), 1080))
        );
        assert_eq!(proxy_target("ftp://127.0.0.1:21"), None);
    }

    #[test]
    fn web_port_8080_not_a_probe_target() {
        // 8080 是常见普通 Web 后台 / 开发服务器端口，不属于代理端口，
        // 探测会把它返回的 HTTP 响应误判成 HTTP 代理，故排除。
        assert!(!LOCAL_PORTS.iter().any(|(port, _, _)| *port == 8080));
    }
}
