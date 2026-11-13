//! 兼容层：socket 中继（SOCKS5 隧道）已搬入 `smartlink-core::sockets`。
//!
//! 本文件只做一次性转出口，teamserver 内部所有 `crate::sockets::*` 引用
//! 自动落到 `smartlink-core`，等 P3 全量迁移完成后连同本文件一起删除。

pub use smartlink_core::sockets::*;
