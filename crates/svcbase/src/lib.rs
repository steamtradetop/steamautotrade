//! svcbase：开源基础框架。只放框架能力（配置 / 日志 / DB 抽象），禁止塞业务表。
//! 依赖方向：私有仓 openscan-core 依赖本仓；本仓不依赖任何私有代码。

/// 金额单位铁律：全链路 i64 分，进系统即换算，对外才转元。
pub type Fen = i64;

/// 元 → 分（入口换算，四舍五入）
pub fn yuan_to_fen(yuan: f64) -> Fen {
    (yuan * 100.0).round() as Fen
}

/// 分 → 元（仅对外展示）
pub fn fen_to_yuan(fen: Fen) -> f64 {
    fen as f64 / 100.0
}

/// 日志级别（框架占位，具体输出由实现决定）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Detail,
    Info,
    Warn,
    Error,
}
