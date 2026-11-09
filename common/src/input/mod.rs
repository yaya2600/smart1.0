//! 2600 输入注入协议的共用逻辑。
//!
//! 本模块只做纯逻辑：消息结构、字节编解码、VK 映射、合批与按键状态跟踪。
//! 它不依赖任何平台 API，也不做 socket 收发，因此可以同时被 master、teamserver
//! 以及 Windows / Linux 两个 agent 引用；真正调用 `SendInput` 或 `uinput` 的
//! 代码留在各自 agent 内。
//!
//! 分层：
//! - [`codec`]：`InputEvent` / `InputBatch` 与 2600 载荷的严格编解码；
//! - [`keymap`]：Windows VK 码与内部逻辑键名的双向映射；
//! - [`batch`]：8～16 ms 窗口合批、去重与超限截断；
//! - [`state`]：当前按下键集合与断线全释放；
//! - [`error`]：以上各层共用的 `InputError`。
//!
//! 协议细节见 `docs/PLAN-SMARTLINK-V1.md` §5「输入注入协议（命令号 2600）」，
//! 命令号常量见 `common/src/demon/commands.rs` 的 `CommandInput = 2600`。

pub mod batch;
pub mod codec;
pub mod error;
pub mod keymap;
pub mod state;

pub use batch::{
    INPUT_COALESCE_DEFAULT_MS, INPUT_COALESCE_MAX_MS, INPUT_COALESCE_MIN_MS, InputBatcher,
    coalesce, limit_events,
};
pub use codec::{
    INPUT_BATCH_HEADER_LEN, INPUT_BATCH_MAX_EVENTS, INPUT_COORD_MAX, INPUT_MOUSE_BUTTON_LEFT,
    INPUT_MOUSE_BUTTON_MIDDLE, INPUT_MOUSE_BUTTON_RIGHT, INPUT_MOUSE_BUTTON_X1,
    INPUT_MOUSE_BUTTON_X2, INPUT_TEXT_MAX_BYTES, INPUT_WHEEL_DELTA_UNIT, InputBatch, InputEvent,
    MouseButton, decode, encode,
};
pub use error::InputError;
pub use keymap::VkKey;
pub use state::InputTracker;
