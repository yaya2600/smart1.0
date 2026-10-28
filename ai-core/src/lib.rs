//! SmartLink AI 操作员公共核心（M2）。
//!
//! 本 crate 只放“与传输无关”的上下文能力：
//! - [`budget`]：上下文窗口预算、token 保守估算与费用计算；
//! - [`compress`]：摘要归一化、去重与预算内压缩；
//! - [`context`]：四层上下文装配与工具配对安全的折叠；
//! - [`loop_guard`]：迭代上限、重复调用检测、中断与插话队列；
//! - [`result_view`]：超长工具结果的保真压缩视图（首尾 + 错误行 + 省略量）。
//!
//! 设计约束：
//! - 估算只求“宁可早压缩”，不假装自己是精确 tokenizer；
//! - 压缩只作用于模型可见视图，原文始终可由 result handle 逐字节回读；
//! - 纯函数优先，便于 golden 评测离线复现。

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod budget;
pub mod compress;
pub mod context;
pub mod loop_guard;
pub mod result_view;
