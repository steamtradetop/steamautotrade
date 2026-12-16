//! Cloudflare Worker thin entry point (public).
//! Responsibilities: receive uploads / persist to D1 / compute strategy / dispatch tasks -- no scanning
//! (Workers bill by CPU time and have no long-running process).
//! Private algorithms (openscanapi / buysell-core etc.) are injected as binary artifacts by internal CI;
//! this public skeleton contains only route assembly + a register_all() placeholder, no private implementation.

/// Register all business controller routes (filled in by private libraries during internal CI builds).
/// The public version has an empty registration and is not end-to-end runnable -- this is expected;
/// trust is established via reproducible builds.
pub fn register_all() -> Vec<&'static str> {
    vec![
        "login", "register", "worker", "proxy", "grab",
        "upload", "price", "verify",
    ]
}

/// Worker entry point (wrangler handler placeholder).
pub async fn fetch() -> &'static str {
    "openscan cf-worker skeleton"
}
