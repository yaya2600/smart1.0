//! SmartLink 业务核心 crate。
//!
//! 本 crate 从原 teamserver 抽出，不含任何 HTTP/REST/WebSocket 层。
//! 业务逻辑（DB、agent 注册表、listener 管理、AI 运行时）直接被 master Tauri command 调用。
//!
//! 阶段 P1 骨架：仅占位，子模块在后续阶段逐步搬入。

// 测试允许 unwrap 断言；生产代码仍由 workspace lint 禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

/// SmartLink 单进程核心状态容器。
///
/// 后续阶段会填入：Database / AgentRegistry / ListenerManager / AiRuntime / EventBus 等。
#[derive(Debug, Default)]
pub struct SmartLinkCore {
    _private: (),
}

impl SmartLinkCore {
    /// 创建一个空核心。P1 骨架占位。
    pub fn new() -> Self {
        Self { _private: () }
    }
}
