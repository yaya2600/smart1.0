//! 兼容层：Demon 传输解析已搬入 `smartlink-core::demon`。
//!
//! 本文件只做一次性转出口，teamserver 内部所有 `crate::demon::*` 引用
//! 自动落到 `smartlink-core`，等 P3 全量迁移完成后连同本文件一起删除。

pub use smartlink_core::demon::*;
