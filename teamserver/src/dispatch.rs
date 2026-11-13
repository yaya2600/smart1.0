//! 兼容层：命令派发已整体搬入 `smartlink-core::dispatch`。
//!
//! teamserver 内部原有调用点（HTTP listener、manager、测试）继续通过本模块访问，
//! 避免一次性改动全部引用路径。

pub use smartlink_core::dispatch::*;
