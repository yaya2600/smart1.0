//! MCP 客户端（占位模块，由 C7 工位填充）。
//!
//! 约束：只做客户端，不做服务端；单 server 崩溃不得影响 AI 主循环。
//!
//! 三个子模块分工：`config` 管序列化契约与设置表键名，`transport` 管
//! stdio 子进程 / HTTP 两条收发通道，`client` 管服务器生命周期、工具发现
//! 与调用分发。对外只暴露 `McpHub` 一个入口，避免调用方各拼一套连接逻辑。

pub mod client;
pub mod config;
pub mod transport;

pub use client::{McpHub, McpServerStatus, McpServerView};
pub use config::McpServerConfig;
