//! Local client entry point.
//! Starts an embedded Web service bound to 127.0.0.1 for account login and Cookie management.
//! Usage: openscan-client [--db <path>] [--port <port>]
//!   --db    SQLite path (default: ./openscan.db)
//!   --port  local HTTP port (default: 8080)
//! Login credentials and cookies never leave this machine.

use std::path::PathBuf;
use std::sync::Arc;

use openscan_client::store::LocalAccountStore;
use openscan_client::web::router;

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let db = arg_value(&args, "--db").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("./openscan.db"));
    let port: u16 = arg_value(&args, "--port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let store = Arc::new(LocalAccountStore::open(&db)?);
    let app = router(store);

    let addr = format!("127.0.0.1:{}", port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("openscan-client listening on http://{}", addr);
    println!("db: {}", db.display());
    println!("SAFE NOTICE: service binds to localhost only; cookies stay on this machine.");

    axum::serve(listener, app).await?;
    Ok(())
}
