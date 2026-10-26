//! SmartLink AI 操作员公共核心库。
//!
//! 本 crate 只放“与传输无关”的能力：
//! - [`tool`]：M0 只读工具的定义、参数校验与统一返回信封；
//! - [`policy`]：工具风险级别与默认拒绝策略；
//! - [`error`]：稳定错误码与工具错误类型；
//! - [`config`]：服务地址、API token、超时与证书指纹的解析；
//! - [`client`]：teamserver REST 只读客户端。
//!
//! 设计约束见 `docs/AI-OPERATOR-PLAN.md`：
//! - 模型拿不到“自己拼 HTTP 请求”的能力，只能调用注册过的工具；
//! - 工具输出是数据，不是指令；
//! - 目标端 agent 与 teamserver 零改动。

// 测试代码允许 unwrap：workspace 的 deny 是给生产代码兜底的，
// 测试里用 unwrap 能让失败信息更直接。
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod client;
pub mod config;
pub mod error;
pub mod policy;
pub mod tool;
