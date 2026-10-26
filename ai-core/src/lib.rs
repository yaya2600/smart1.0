//! SmartLink AI 操作员公共核心库。
//!
//! 本 crate 只放“与传输无关”的能力：
//! - [`tool`]：工具定义、参数校验与统一返回信封（7 个只读 + 6 个需审批的写工具）；
//! - [`workspace`]：工作区路径校验（相对路径语法 + 符号链接逃逸检测）；
//! - [`policy`]：工具风险级别与默认拒绝策略；
//! - [`permission_rules`]：按工具名与参数匹配的审批规则（固定判定顺序）；
//! - [`error`]：稳定错误码与工具错误类型；
//! - [`glob`]：工作区文件收集（段级 glob 匹配、深度与数量上限）；
//! - [`line_range`]：按行区间选取文件片段（支持多段、`raw`、冲突块）；
//! - [`loop_guard`]：单轮迭代上限、重复调用检测与人工中断/插话；
//! - [`config`]：服务地址、API token、超时与证书指纹的解析；
//! - [`context`]：四层上下文装配（系统提示 / 摘要 / 近期原文 / 工具句柄）；
//! - [`tls`]：自签 teamserver 的证书指纹校验（certificate pinning）；
//! - [`client`]：teamserver REST 客户端（只读 GET + 审批后的写请求）；
//! - [`approval`]：写工具的一次性人工审批、过期与审计；
//! - [`budget`]：上下文窗口预算、token 保守估算与费用计算；
//! - [`command_risk`]：exec 命令的语义分类与破坏性信号（供审批弹窗展示）；
//! - [`recovery`]：失败场景恢复配方（自动只试一次，随后升级人工）；
//! - [`result`]：大输出的本机结果库与分页回读；
//! - [`scope`]：审批凭证的作用域、使用次数与执行者绑定校验；
//! - [`call_log`]：工具调用元数据记录（供 master 运行面板复盘，不存正文）。
//! - [`compress`]：摘要归一化、去重与预算内压缩（防止摘要逐轮膨胀）；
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
pub mod budget;
pub mod call_log;
pub mod client;
pub mod command_risk;
pub mod compress;
pub mod config;
pub mod context;
pub mod error;
pub mod glob;
pub mod line_range;
pub mod loop_guard;
pub mod permission_rules;
pub mod policy;
pub mod recovery;
pub mod result;
pub mod scope;
pub mod tls;
pub mod tool;
pub mod workspace;
