//! SmartLink 传输层 crate（edge）。
//!
//! 职责：把外部 agent 的 HTTP(S) 请求翻译成 `smartlink-core` 的调用，并把
//! `smartlink-core` 的响应翻译回 Demon 协议字节。本层不做业务判定。
//!
//! 分层：`master → edge → core → common`。core 不允许反向依赖本 crate。
//! `metrics` / `rate_limiter` 目前随 listener 一起暂居本 crate，P1c-2b-2
//! 会按 PLAN v1.4 的删除清单（D58 / D60）移除。

// 测试用例大量使用 unwrap 做断言；只在 cfg(test) 编译中放开，生产代码仍禁止。
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod api_error;
pub mod listeners;
pub mod metrics;
pub mod rate_limiter;
