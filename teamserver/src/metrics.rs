//! 兼容 shim：P1c-2b 起 metrics 实现位于 `smartlink-edge`。
//!
//! P1c-2b-2 会按 PLAN v1.4（D58）删除该模块。
pub use smartlink_edge::metrics::*;
