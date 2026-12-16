//! svcbase: open-source base framework. Framework capabilities only (config / logging / DB abstraction);
//! no business tables here.
//! Dependency direction: the private repo (openscan-core) depends on this crate; this crate never depends on private code.

/// Monetary unit invariant: i64 fen (cents) end to end. Convert on ingress; convert to yuan only for display.
pub type Fen = i64;

/// Yuan -> fen (ingress conversion, rounded).
pub fn yuan_to_fen(yuan: f64) -> Fen {
    (yuan * 100.0).round() as Fen
}

/// Fen -> yuan (display only).
pub fn fen_to_yuan(fen: Fen) -> f64 {
    fen as f64 / 100.0
}

/// Log level (framework placeholder; actual output is decided by the implementation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Detail,
    Info,
    Warn,
    Error,
}
