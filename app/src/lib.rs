//! SmartLink 单进程装配层。
//!
//! 本 crate 只做一件事：把 `smartlink-core`（业务）与 `smartlink-edge`（HTTP 传输）
//! 装配成唯一的 [`Core`] 状态对象，让 master（Tauri 2 UI）在同一进程内直接调用。
//!
//! 设计约束（用户已拍板）：
//! - 单进程、单用户、单二进制：不存在 teamserver 与 master 之间的网络协议；
//! - 不提供 REST / WebSocket 操作台接口，不存在 operator、RBAC、登录与团队审计；
//! - Demon agent 协议一字节不改，HTTP listener 仍由 edge 层承担；
//! - AI 能力全部保留并加强，工具调用通过 [`core::CoreDispatch`] 直接落到本进程。
//!
//! 分层：`master → app → edge → core → common`。本 crate 不反向依赖 master。

// 测试代码大量使用 unwrap 断言；只在 cfg(test) 构建中放开，生产代码仍受 workspace lint 约束。
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod core;

pub use crate::core::{BootError, BootOptions, Core};
