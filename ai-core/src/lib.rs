//! SmartLink AI 操作员公共核心库。
//!
//! 本 crate 只放“与传输无关”的能力：
//! - [`tool`]：工具定义、参数校验与统一返回信封（7 个只读 + 6 个需审批的写工具）；
//! - [`policy`]：工具风险级别与默认拒绝策略；
//! - [`error`]：稳定错误码与工具错误类型；
//! - [`config`]：服务地址、API token、超时与证书指纹的解析；
//! - [`tls`]：自签 teamserver 的证书指纹校验（certificate pinning）；
//! - [`client`]：teamserver REST 客户端（只读 GET + 审批后的写请求）；
//! - [`approval`]：写工具的一次性人工审批、过期与审计；
//! - [`result`]：大输出的本机结果库与分页回读；
//! - [`call_log`]：工具调用元数据记录（供 master 运行面板复盘，不存正文）。
//!
//! 设计约束见 `docs/AI-OPERATOR-PLAN.md`：
//! - 模型拿不到“自己拼 HTTP 请求”的能力，只能调用注册过的工具；
//! - 工具输出是数据，不是指令；
//! - 写工具必须由人在本机批准，模型不能自我批准；
//! - 目标端 agent 与 teamserver 零改动。

// 测试代码允许 unwrap：workspace 的 deny 是给生产代码兜底的，
// 测试里用 unwrap 能让失败信息更直接。
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod approval;
pub mod call_log;
pub mod client;
pub mod config;
pub mod error;
pub mod policy;
pub mod result;
pub mod tls;
pub mod tool;
