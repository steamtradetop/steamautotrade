//! CF Worker 薄入口骨架（公开）。
//! 职责：收上传 / 存 D1 / 算策略 / 派单 —— 不扫描（Worker CPU 计费、无常驻进程）。
//! 私有算法（openscanapi / buysell-core 等）以二进制制品在内部 CI 注入，
//! 本公开骨架只含路由装配 + register_all() 占位，不含私有实现。

/// 注册所有业务控制器路由（内部 CI 构建时由私有库填充实现）。
/// 公开版本只有空注册，端到端跑不通——这是预期的，取信靠可复现构建。
pub fn register_all() -> Vec<&'static str> {
    vec![
        "login", "register", "worker", "proxy", "grab",
        "upload", "price", "verify",
    ]
}

/// Worker 入口（wrangler handler 占位）
pub async fn fetch() -> &'static str {
    "openscan cf-worker skeleton"
}
