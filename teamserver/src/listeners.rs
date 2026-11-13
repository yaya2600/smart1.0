//! 兼容 shim：P1c-2b 起 listener 实现位于 `smartlink-edge`。
//!
//! teamserver 仍在过渡期，本模块只做同名转出，P3 合并进 master 后整体删除。
pub use smartlink_edge::listeners::*;
