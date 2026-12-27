//! BUFF 本地登录辅助（路线 B：隔离浏览器实例 + 本地调试通道）。
//!
//! 边界（与项目硬约束一致）：
//! - 只启动一个隔离浏览器实例导航到 BUFF 登录页，由用户本人在窗口内完成登录；
//! - 客户端不代填账号密码、不调用任何 BUFF 业务接口（商品/订单/库存等）；
//! - 仅通过本机 127.0.0.1 的调试通道读取本实例会话 Cookie，提取 `session` 与
//!   `csrf_token` 后回填本机 SQLite；Cookie 不上传中心。
//!
//! 说明：浏览器实例定位、进程与配置目录生命周期由本模块管理；调试通道只连本机。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::proxy;
use crate::store::LocalAccountStore;

/// 登录会话最长等待时间，超时未取到 Cookie 即判定失败。
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// 等待浏览器写出调试端口文件的轮询时长。
const PORT_WAIT: Duration = Duration::from_secs(3);
const BUFF_HOST: &str = "buff.163.com";
const BUFF_URL: &str = "https://buff.163.com/";

/// 单个账号的登录会话状态（回显给前端，不回显 Cookie 明文）。
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    /// 未启动（没有在跑的浏览器实例）。
    Idle,
    /// 浏览器已弹出，等待用户完成登录。
    Waiting,
    /// 已取到 Cookie 并回填本机。
    Ready,
    /// 启动失败或超时。
    Failed(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct LoginStatus {
    pub state: LoginState,
    pub message: String,
}

struct Session {
    child: Child,
    profile_dir: PathBuf,
    port: u16,
    state: LoginState,
    started_at: Instant,
}

/// 各账号的隔离浏览器实例注册表。可克隆，放入应用状态。
#[derive(Clone, Default)]
pub struct BuffLoginManager {
    inner: Arc<Mutex<HashMap<i64, Session>>>,
}

impl BuffLoginManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 为指定账号启动一个隔离浏览器实例打开 BUFF 登录页。
    /// 若已有旧实例，先关闭再重启。
    pub async fn start(
        &self,
        store: &LocalAccountStore,
        account_id: i64,
        exe_dir: &Path,
    ) -> Result<LoginStatus, String> {
        self.close(account_id)?;

        let browser = find_browser().ok_or_else(|| {
            "未找到可用的系统浏览器（Edge 或 Chrome），无法弹出登录窗口".to_string()
        })?;

        let profile_dir = exe_dir.join(format!(".buff-login-{}", account_id));
        let _ = std::fs::remove_dir_all(&profile_dir);
        std::fs::create_dir_all(&profile_dir)
            .map_err(|e| format!("无法创建浏览器配置目录: {}", e))?;

        let mut cmd = std::process::Command::new(browser);
        cmd.arg(format!("--user-data-dir={}", profile_dir.display()));
        cmd.arg("--remote-debugging-port=0");
        cmd.arg("--no-first-run");
        cmd.arg("--no-default-browser-check");
        cmd.arg("--disable-features=Translate");
        cmd.arg("--disable-features=msEdgeSidebar,msEdgeStartupBoost");

        // 复用与登录 Steam 同一套本地代理设置；直连模式不加代理参数。
        if let proxy::ResolvedProxy::Use(url) = proxy::resolve_for_login(store).await {
            if !url.trim().is_empty() {
                cmd.arg(format!("--proxy-server={}", url.trim()));
            }
        }

        cmd.arg(BUFF_URL);

        let child = cmd
            .spawn()
            .map_err(|e| format!("启动浏览器失败: {}", e))?;

        // 等待 DevToolsActivePort 文件写出，读取实际调试端口。
        let port = wait_debug_port(&profile_dir, PORT_WAIT)
            .ok_or_else(|| "浏览器启动后未开放本地调试端口".to_string())?;

        let session = Session {
            child,
            profile_dir,
            port,
            state: LoginState::Waiting,
            started_at: Instant::now(),
        };
        self.inner.lock().unwrap().insert(account_id, session);

        Ok(LoginStatus {
            state: LoginState::Waiting,
            message: "请在弹出的浏览器窗口完成 BUFF 登录，成功后会自动回填".to_string(),
        })
    }

    /// 查询登录状态；Waiting 时尝试通过调试通道读取一次 Cookie，齐全则回填。
    /// 注意：锁内只取快照，调试通道读取在锁外进行，避免 MutexGuard 跨 await 导致 future 非 Send。
    pub async fn status(
        &self,
        store: &LocalAccountStore,
        account_id: i64,
    ) -> Result<LoginStatus, String> {
        struct Snap {
            port: u16,
            state: LoginState,
            started_at: Instant,
            exited: bool,
        }

        let snap = {
            let mut guard = self.inner.lock().unwrap();
            match guard.get_mut(&account_id) {
                Some(s) => Some(Snap {
                    port: s.port,
                    state: s.state.clone(),
                    started_at: s.started_at,
                    exited: s.child.try_wait().map(|o| o.is_some()).unwrap_or(false),
                }),
                None => None,
            }
        };

        let Some(snap) = snap else {
            return Ok(LoginStatus {
                state: LoginState::Idle,
                message: "未启动登录窗口".to_string(),
            });
        };

        if snap.state == LoginState::Ready {
            return Ok(LoginStatus {
                state: LoginState::Ready,
                message: "BUFF 已绑定".to_string(),
            });
        }

        if snap.started_at.elapsed() > LOGIN_TIMEOUT {
            let mut guard = self.inner.lock().unwrap();
            if let Some(s) = guard.get_mut(&account_id) {
                s.state = LoginState::Failed("登录超时，请重新打开窗口".to_string());
            }
            return Ok(LoginStatus {
                state: LoginState::Failed("登录超时，请重新打开窗口".to_string()),
                message: "登录超时，请重新打开窗口".to_string(),
            });
        }

        if snap.exited {
            let mut guard = self.inner.lock().unwrap();
            if let Some(s) = guard.get_mut(&account_id) {
                s.state = LoginState::Failed("登录窗口已关闭".to_string());
            }
            return Ok(LoginStatus {
                state: LoginState::Failed("登录窗口已关闭".to_string()),
                message: "登录窗口已关闭".to_string(),
            });
        }

        match read_buff_cookie(snap.port).await {
            Ok(Some(cookie)) => {
                store
                    .update_buff_cookie(account_id, &cookie)
                    .map_err(|e| format!("回填 BUFF Cookie 失败: {}", e))?;
                let mut guard = self.inner.lock().unwrap();
                if let Some(s) = guard.get_mut(&account_id) {
                    s.state = LoginState::Ready;
                }
                Ok(LoginStatus {
                    state: LoginState::Ready,
                    message: "BUFF 登录成功，已自动回填".to_string(),
                })
            }
            Ok(None) => Ok(LoginStatus {
                state: LoginState::Waiting,
                message: "等待在浏览器窗口完成登录…".to_string(),
            }),
            Err(e) => Ok(LoginStatus {
                state: LoginState::Waiting,
                message: format!("读取登录状态中…（{}）", e),
            }),
        }
    }

    /// 关闭指定账号的浏览器实例并清理其配置目录。
    pub fn close(&self, account_id: i64) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        if let Some(mut session) = guard.remove(&account_id) {
            let _ = session.child.kill();
            let _ = session.child.wait();
            let _ = std::fs::remove_dir_all(&session.profile_dir);
        }
        Ok(())
    }

    /// 关闭所有实例（客户端退出时调用）。
    pub fn shutdown(&self) {
        let mut guard = self.inner.lock().unwrap();
        for (_, mut session) in guard.drain() {
            let _ = session.child.kill();
            let _ = session.child.wait();
            let _ = std::fs::remove_dir_all(&session.profile_dir);
        }
    }
}

impl Session {
    fn state_message(&self) -> String {
        match &self.state {
            LoginState::Idle => "未启动登录窗口".to_string(),
            LoginState::Waiting => "等待在浏览器窗口完成登录…".to_string(),
            LoginState::Ready => "BUFF 已绑定".to_string(),
            LoginState::Failed(m) => m.clone(),
        }
    }
}

/// 在常见安装路径里找 Edge，其次 Chrome；找不到返回 None。
fn find_browser() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let candidates: Vec<PathBuf> = [
            ("ProgramFiles(x86)", r"Microsoft\Edge\Application\msedge.exe"),
            ("ProgramFiles", r"Microsoft\Edge\Application\msedge.exe"),
            ("LocalAppData", r"Microsoft\Edge\Application\msedge.exe"),
            ("ProgramFiles", r"Google\Chrome\Application\chrome.exe"),
            ("ProgramFiles(x86)", r"Google\Chrome\Application\chrome.exe"),
            ("LocalAppData", r"Google\Chrome\Application\chrome.exe"),
        ]
        .iter()
        .filter_map(|(env_key, rel)| {
            std::env::var(env_key).ok().map(|base| PathBuf::from(base).join(rel))
        })
        .collect();
        candidates.into_iter().find(|p| p.exists())
    }
    #[cfg(not(target_os = "windows"))]
    {
        // 开发机（Linux）没有 Windows 浏览器；真机在 Windows 上运行。
        None
    }
}

/// 轮询读取浏览器写出的 `DevToolsActivePort` 文件首行调试端口。
fn wait_debug_port(profile_dir: &Path, timeout: Duration) -> Option<u16> {
    let deadline = Instant::now() + timeout;
    loop {
        let port_file = profile_dir.join("DevToolsActivePort");
        if let Ok(content) = std::fs::read_to_string(&port_file) {
            if let Some(first) = content.lines().next() {
                if let Ok(port) = first.trim().parse::<u16>() {
                    return Some(port);
                }
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

struct Cookie {
    name: String,
    value: String,
    domain: String,
}

/// 从 `/json/list` 里挑出 BUFF 页面标签页的 page 级调试端点。
/// 新版 Chromium/Edge 只在 page target 上暴露 Network 域；browser 级端点调
/// `Network.getAllCookies` 会返回 "wasn't found"。页面尚未注册时返回 None。
async fn pick_buff_page_ws(client: &reqwest::Client, base: &str) -> Option<String> {
    let list_url = format!("{}/json/list", base);
    let list: serde_json::Value = client
        .get(&list_url)
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let targets = list.as_array()?;
    for target in targets {
        let ty = target.get("type").and_then(|v| v.as_str()).unwrap_or_default();
        let url = target.get("url").and_then(|v| v.as_str()).unwrap_or_default();
        let ws = target
            .get("webSocketDebuggerUrl")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if ty == "page" && url.contains(BUFF_HOST) && !ws.is_empty() {
            return Some(ws.to_string());
        }
    }
    None
}

/// 浏览器级调试端点（兜底；在新版 Chromium/Edge 上 Network 域可能不可用）。
async fn browser_ws(client: &reqwest::Client, base: &str) -> Option<String> {
    let version_url = format!("{}/json/version", base);
    let version: serde_json::Value = client
        .get(&version_url)
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    version
        .get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// 通过本机调试通道读取 BUFF 域 Cookie；齐全返回回填用 Cookie 串，否则 None。
async fn read_buff_cookie(port: u16) -> Result<Option<String>, String> {
    // 调试通道只连 127.0.0.1，必须直连，不能走系统/手动代理。
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("本地调试通道初始化失败: {}", e))?;
    let base = format!("http://127.0.0.1:{}", port);

    // 优先 page 级端点（BUFF 标签页），找不到再回退 browser 级端点。
    let ws_url = match pick_buff_page_ws(&client, &base).await {
        Some(ws) => ws,
        None => browser_ws(&client, &base)
            .await
            .ok_or_else(|| "调试通道未返回 WebSocket 地址".to_string())?,
    };

    let cookies = fetch_cookies(&ws_url).await?;

    let mut session = String::new();
    let mut csrf = String::new();
    for c in cookies {
        if !c.domain.contains(BUFF_HOST) {
            continue;
        }
        match c.name.as_str() {
            "session" => session = c.value,
            "csrf_token" => csrf = c.value,
            _ => {}
        }
    }

    if session.is_empty() || csrf.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!("session={}; csrf_token={}", session, csrf)))
}

/// 连到浏览器调试 WebSocket，调用 `Network.getAllCookies` 取回 Cookie 列表。
async fn fetch_cookies(ws_url: &str) -> Result<Vec<Cookie>, String> {
    let (mut ws, _) = connect_async(ws_url)
        .await
        .map_err(|e| format!("WebSocket 连接失败: {}", e))?;

    let request = serde_json::json!({
        "id": 1,
        "method": "Network.getAllCookies",
        "params": {}
    });
    ws.send(Message::Text(request.to_string().into()))
        .await
        .map_err(|e| format!("WebSocket 发送失败: {}", e))?;

    let result: serde_json::Value = loop {
        let msg = ws
            .next()
            .await
            .ok_or_else(|| "调试通道已关闭".to_string())?
            .map_err(|e| format!("WebSocket 接收失败: {}", e))?;
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
            Message::Close(_) => return Err("调试通道已关闭".to_string()),
            _ => continue,
        };
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("调试通道消息解析失败: {}", e))?;
        if value.get("id").and_then(|v| v.as_i64()) == Some(1) {
            break value;
        }
    };

    let cookies = result
        .pointer("/result/cookies")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "调试通道未返回 Cookie 列表".to_string())?;

    Ok(cookies
        .iter()
        .filter_map(|c| {
            Some(Cookie {
                name: c.get("name")?.as_str()?.to_string(),
                value: c.get("value")?.as_str()?.to_string(),
                domain: c.get("domain")?.as_str().unwrap_or_default().to_string(),
            })
        })
        .collect())
}
