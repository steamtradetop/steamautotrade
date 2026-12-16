//! openscan-client：开源采集客户端。登录取 Cookie / 抢任务 / 扫描取价 / 上传 / 下单执行(M9)。
//! 公开可审计——用户要能确认"没恶意下单"。

use protocol::{Decision, ScanItem};

/// 客户端能力契约（实现略，骨架）
pub struct Client;

impl Client {
    /// 登录取 Cookie（本地完成，Cookie 不上传中心）
    pub fn login(&self, _account: &str) -> Result<String, ClientError> {
        // TODO: 平台登录 → 提取 Cookie 引用
        Err(ClientError::NotImplemented)
    }

    /// 采集饰品行情 → 上传（金额单位=分，见 svcbase::Fen）
    pub fn scan(&self) -> Result<Vec<ScanItem>, ClientError> {
        // TODO: SteamDT /base + /price/batch 取价 → 换算成分
        Ok(vec![])
    }

    /// 执行策略决策（下单侧，公开可审计）
    pub fn execute(&self, _d: &Decision) -> Result<(), ClientError> {
        // TODO: 接收决策 → 调 Steam/BUFF 下单 → 回写订单
        Err(ClientError::NotImplemented)
    }
}

#[derive(Debug)]
pub enum ClientError {
    NotImplemented,
    CookieExpired,
    Network(String),
}
