//! 远程会话（SSH / RDP）底座。
//!
//! 传输实现分住两处：[`ssh`] / [`ssh_pty`] 走 russh，[`rdp`] 走 ironrdp；
//! 本模块只放公共类型、日志 target 与子模块出口，不碰 Tauri、不碰数据库。

// 测试允许 unwrap 断言；生产代码仍由 workspace lint 禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

/// 远程会话统一 tracing target。
///
/// 单独开 `RUST_LOG=smartlink_remote=debug` 就只看 SSH/RDP 链路，
/// 不会被 agent 心跳与屏幕 UDP 的日志刷掉。
pub const REMOTE_LOG_TARGET: &str = "smartlink_remote";

pub mod input;
pub mod rdp;
pub mod rdp_registry;
pub mod session;
pub mod sftp;
pub mod ssh;
pub mod ssh_pty;
pub mod targets;
pub mod vault;

// 对外只暴露一份公共类型：上层写 `remote::RemoteManager` 即可，
// 不必记住这些类型住在 `session` 子模块里；子模块拆分只是源码组织手段。
pub use rdp_registry::{RDP_FRAME_PENDING, RdpRegistry};
pub use session::{
    RemoteManager, RemoteProtocol, RemoteSessionId, RemoteSessionInfo, SessionState,
    TERMINAL_SESSION_RETENTION_MS,
};
pub use sftp::{SftpEntry, SftpManager};
pub use targets::{RemoteTarget, RemoteTargetDraft, RemoteTargets};
pub use vault::RemoteVault;
