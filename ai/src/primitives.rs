//! AI 纯逻辑原语（由原独立 `ai-core` crate 并入 `smartlink-ai`）。
//!
//! 全部无网络、无数据库、无 Tauri 依赖，便于单测与 `golden_runner` 离线回放：
//! - [`budget`]：上下文窗口预算、token 保守估算与费用计算；
//! - [`compress`]：摘要归一化、去重与预算内压缩；
//! - [`context`]：四层上下文装配与工具配对安全的折叠；
//! - [`loop_guard`]：迭代上限、重复调用检测、中断与插话队列；
//! - [`result_view`]：超长工具结果的保真压缩视图（首尾 + 错误行 + 省略量）。

pub mod budget;
pub mod compress;
pub mod context;
pub mod loop_guard;
pub mod result_view;
