//! 兼容层：agent 存活监控已搬入 `smartlink-core::agent_liveness`。
//!
//! 本文件只做一次性转出口，teamserver 内部所有 `crate::agent_liveness::*` 引用
//! 自动落到 `smartlink-core`，等 P3 全量迁移完成后连同本文件一起删除。

pub use smartlink_core::agent_liveness::{AgentLivenessMonitor, spawn_agent_liveness_monitor};
