//! 兼容层：图片格式识别已搬入 `smartlink-core::image_format`。
//!
//! 本文件只做一次性转出口，teamserver 内部所有 `crate::image_format::*` 引用
//! 自动落到 `smartlink-core`，等 P3 全量迁移完成后连同本文件一起删除。

pub use smartlink_core::image_format::*;
