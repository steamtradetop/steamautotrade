//! Local client entry point (double-click to run).
//! Starts an embedded Web service bound to 127.0.0.1 and opens the default browser to it.
//! All account data and cookies stay on this machine; no command line or env var is required.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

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

/// Used by the self-updater: the new EXE waits for the old process to exit before it
/// binds the local port, so the user never sees a "port in use" hiccup.
fn wait_for_pid_exit(pid: u32) {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        loop {
            let out = Command::new("tasklist")
                .args(["/FI", &format!("PID eq {}", pid), "/NH"])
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

    let store = Arc::new(LocalAccountStore::open(&db)?);
    let app = router(store);
    let (listener, port) = bind_local(preferred_port).await?;

    let url = format!("http://127.0.0.1:{}/", port);
    println!("Steamtop listening on {}", url);
    println!("db: {}", db.display());
    println!("Safe: service binds to localhost only; cookies stay on this machine.");

    // Open the browser automatically after the listener is ready.
    open_browser(&url);

    axum::serve(listener, app).await?;
    Ok(())
}
