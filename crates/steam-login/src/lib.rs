//! steam-login【开源】：Steam Cookie 登录算法。
//!
//! 基于用户名 / 密码 / SDA(shared_secret) 登录 Steam，获取新 Cookie。
//! 参考 steamguard-cli 的公开协议实现——**登录取信，全部开源**。
//!
//! ## 公私共用机制（关键）
//!
//! 登录算法本身是纯逻辑，不碰任何私有框架。私有耦合被抽成两个 trait：
//!
//! - [`AccountStore`]：账号读写（密码 / SDA / cookie）。公开仓只定义 trait，
//!   私有仓 openscan-core 实现它接自己的 DB（SteamUserTrade）。
//! - [`Logger`]：日志输出。私有仓接自己的 MyLogger。
//!
//! 于是**登录算法只有一份（本仓）**，公开客户端直接用；私有仓通过实现 trait
//! 复用同一套算法，只是把存储和日志换成自己的。代码不重复、不 submodule。

mod login;
mod proto;
mod sda;

pub use login::{LoginError, LoginOutcome, SteamLogin};
pub use proto::*;
pub use sda::decrypt_sda;
use async_trait::async_trait;
use serde_json::Value;

/// 账号存储契约——私有仓实现，把登录算法接到自己的数据库。
/// 公开仓不知道数据存哪、怎么同步，只按这个接口取/存。
#[async_trait]
pub trait AccountStore: Send + Sync {
    /// 按账号名取凭据。返回 (steamid, 密码, SDA base64, 旧 cookie, 行标识)。
    async fn load(&self, suser: &str) -> Result<AccountCredential, String>;

    /// 登录成功后写回新 cookie / steamid。row_id 用于定位行；reason 供审计。
    async fn save_cookie(
        &self,
        row_id: &str,
        new_cookie: &str,
        steamid: &str,
        reason: &str,
    ) -> Result<(), String>;
}

/// 账号凭据（从存储层取出，喂给登录算法）
#[derive(Debug, Clone)]
pub struct AccountCredential {
    pub row_id: String,
    pub steamid: String,
    pub password: String,
    /// SDA 数据（base64，含 shared_secret 等），由 decrypt_sda 解出
    pub sda: String,
    pub old_cookie: String,
}

/// 日志契约——私有仓接自己的日志实现；公开客户端可用自带的 PrintLogger。
pub trait Logger: Send + Sync {
    fn log(&self, msg: &str);
}

/// 公开客户端用的默认 logger（打印到 stdout）
pub struct PrintLogger;
impl Logger for PrintLogger {
    fn log(&self, msg: &str) {
        println!("[steam-login] {}", msg);
    }
}

/// 空 logger（不输出）
pub struct NoopLogger;
impl Logger for NoopLogger {
    fn log(&self, _msg: &str) {}
}

/// 供 trait 默认实现里引用的 Value 类型再导出（私有仓拼审计字段用）
pub type JsonValue = Value;
