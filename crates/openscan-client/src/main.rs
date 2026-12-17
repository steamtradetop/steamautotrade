//! Local client entry point (double-click to run).
//! Starts an embedded Web service bound to 127.0.0.1 and opens the default browser to it.
//! All account data and cookies stay on this machine; no command line or env var is required.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use openscan_client::store::LocalAccountStore;
use openscan_client::web::router;

fn default_db_path() -> PathBuf {
    // Store the database next to the executable, not in the (unpredictable) double-click cwd.
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Steamtop"));
    exe.parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("Steamtop.db")
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        match Command::new("tasklist")
            .args(["/FI", &format!("PID eq {}", pid), "/NH"])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW: no console flash on double-click
            .output()
        {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        Path::new(&format!("/proc/{}", pid)).exists()
    }
}

struct InstanceGuard {
    path: PathBuf,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Return None when another live Steamtop process already owns the lock file.
fn acquire_instance_lock(dir: &Path) -> Option<InstanceGuard> {
    let path = dir.join("Steamtop.instance.lock");
    for _ in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write;
                let _ = writeln!(f, "{}", std::process::id());
                return Some(InstanceGuard { path });
            }
            Err(_) => {
                let stale = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .map(|p| !pid_alive(p) || p == std::process::id())
                    .unwrap_or(true);
                if stale {
                    let _ = std::fs::remove_file(&path);
                } else {
                    return None;
                }
            }
        }
    }
    None
}

/// Used by the self-updater: the new EXE waits for the old process to exit before it
/// binds the local port, so the user never sees a "port in use" hiccup.
fn wait_for_pid_exit(pid: u32) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        loop {
            let out = Command::new("tasklist")
                .args(["/FI", &format!("PID eq {}", pid), "/NH"])
                .creation_flags(0x08000000) // CREATE_NO_WINDOW
                .output();
            let running = match out {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stdout);
                    !text.contains("No tasks are running") && text.contains(&pid.to_string())
                }
                Err(_) => false,
            };
            if !running {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let proc_path = std::path::PathBuf::from(format!("/proc/{}", pid));
        while proc_path.exists() {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

/// Bind to the requested port, or try the next few ports if it is taken.
async fn bind_local(preferred: u16) -> Result<(tokio::net::TcpListener, u16), std::io::Error> {
    let mut last = None;
    for port in preferred..preferred.saturating_add(20) {
        match tokio::net::TcpListener::bind(format!("127.0.0.1:{}", port)).await {
            Ok(l) => return Ok((l, port)),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AddrInUse, "no free port in range")
    }))
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW: no extra console flash
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pid) = arg_value(&args, "--wait-for-exit").and_then(|v| v.parse::<u32>().ok()) {
        wait_for_pid_exit(pid);
    }
    let db = arg_value(&args, "--db").map(PathBuf::from).unwrap_or_else(default_db_path);
    let preferred_port: u16 = arg_value(&args, "--port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let _instance_guard = match acquire_instance_lock(&exe_dir) {
        Some(g) => g,
        None => return Ok(()),
    };

    let store = Arc::new(LocalAccountStore::open(&db)?);

    // Generate and start the restart watchdog ourselves; users never need to
    // know about or install an external script.
    if let Some(dir) = db.parent() {
        openscan_client::update::ensure_watchdog(dir);
    }

    // Check GitHub on a schedule: once shortly after startup, then once every
    // 24 hours. When a newer release exists, download, verify, install and
    // restart automatically — no click in the Web UI required.
    {
        let auto_store = store.clone();
        tokio::spawn(async move {
            const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
            const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 3600);
            tokio::time::sleep(FIRST_CHECK_DELAY).await;
            loop {
                let resolved = openscan_client::proxy::resolve_for_login(&auto_store).await;
                if let Ok(info) = openscan_client::update::check(&resolved).await {
                    if info.available {
                        let _ = openscan_client::update::install(&resolved).await;
                    }
                }
                tokio::time::sleep(CHECK_INTERVAL).await;
            }
        });
    }

    let buff_login = Arc::new(openscan_client::buff_login::BuffLoginManager::new());
    let app = router(store, exe_dir.clone(), buff_login.clone());
    let (listener, port) = bind_local(preferred_port).await?;

    let url = format!("http://127.0.0.1:{}/", port);
    println!("Steamtop listening on {}", url);
    println!("db: {}", db.display());
    println!("Safe: service binds to localhost only; cookies stay on this machine.");

    // Open the browser automatically after the listener is ready.
    open_browser(&url);

    axum::serve(listener, app).await?;

    // 退出时关闭仍在运行的登录浏览器实例，避免残留孤儿进程。
    buff_login.shutdown();
    Ok(())
}
