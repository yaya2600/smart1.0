//! 2600 输入协议的公共错误类型。
//!
//! 错误只描述「本端数据不合法」或「调用参数越界」，不覆盖网络错误：
//! 2600 走 TCP 命令通道，收发失败由命令通道自己的错误类型表达。
//!
//! 设计原则：**不静默截断、不猜测未知取值**。解码端遇到未知事件标签、
//! 未知鼠标键、非法布尔字节时直接报错，让上层计一次协议错误并断开这一批，
//! 而不是把坏事件当成空操作继续注入。

use thiserror::Error;

/// 2600 输入协议在构造、编码、解码、合批阶段的错误。
///
/// 所有变体都是确定性错误：同样的输入必然得到同样的错误，便于单测断言，
/// 也便于 agent 侧把错误码映射成审计日志里的固定分类。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InputError {
    /// 字节数连批次头（`seq u32` + `count u8`）都不够。
    #[error("input batch too short: need at least {needed} bytes, got {actual}")]
    TooShort {
        /// 解析该结构至少需要的字节数。
        needed: usize,
        /// 调用方实际传入的字节数。
        actual: usize,
    },
    /// 批次声明的事件全部解析完后，尾部还有多余字节。
    ///
    /// 这通常意味着发送端和接收端的协议版本不一致，或者 TCP 流被拼接错位；
    /// 继续解析会把下一条消息当成事件，因此必须拒绝。
    #[error("input batch has {remaining} trailing bytes")]
    TrailingBytes {
        /// 多余字节数。
        remaining: usize,
    },
    /// 事件数超过协议硬上限。
    #[error("input batch has {count} events, limit is {max}")]
    TooManyEvents {
        /// 实际事件数。
        count: usize,
        /// 协议允许的上限，见 [`crate::input::codec::INPUT_BATCH_MAX_EVENTS`]。
        max: usize,
    },
    /// 事件数为 0。
    ///
    /// 空批次没有任何语义，反而会浪费一个序号；发送端应直接跳过。
    #[error("input batch must contain at least one event")]
    EmptyBatch,
    /// 批次头声明的事件数多于实际能解析出的事件数。
    ///
    /// 与 [`InputError::IncompleteEvent`] 的区别：这里是在事件边界上
    /// 正好没有字节了，说明 `count` 字段写大了；后者是事件体内部被截断。
    #[error("input batch declared {declared} events but only {decoded} could be decoded")]
    EventCountMismatch {
        /// 批次头声明的事件数。
        declared: usize,
        /// 实际成功解析的事件数。
        decoded: usize,
    },
    /// 事件标签不是本协议定义的取值。
    #[error("unknown input event tag: {0}")]
    UnknownEventTag(u8),
    /// 鼠标按键编号不是本协议定义的取值。
    #[error("unknown mouse button: {0}")]
    UnknownMouseButton(u8),
    /// 布尔字段出现了 0 / 1 以外的字节。
    #[error("invalid boolean byte for {field}: {value}")]
    InvalidBoolean {
        /// 字段名，用于定位是按下位还是其它布尔字段。
        field: &'static str,
        /// 实际字节值。
        value: u8,
    },
    /// 事件体声明的长度超过剩余字节。
    #[error("input event tag {tag} needs {needed} body bytes, only {remaining} left")]
    IncompleteEvent {
        /// 事件标签。
        tag: u8,
        /// 事件体需要的字节数（不含标签字节）。
        needed: usize,
        /// 实际剩余字节数（不含标签字节）。
        remaining: usize,
    },
    /// 文本事件的 UTF-8 字节数超过 `u16` 能表达的长度。
    #[error("input text too long: {len} bytes, limit is {max}")]
    TextTooLong {
        /// 实际字节数。
        len: usize,
        /// 协议上限，见 [`crate::input::codec::INPUT_TEXT_MAX_BYTES`]。
        max: usize,
    },
    /// 文本事件的载荷不是合法 UTF-8。
    #[error("input text is not valid UTF-8")]
    InvalidUtf8,
    /// 绝对坐标超出 `0..=65535`。
    ///
    /// `InputEvent` 内部用 `u16` 存储，越界只可能发生在把 `u32` / `i32`
    /// 转换进来的构造阶段，因此单独给出带轴名的错误。
    #[error("absolute coordinate {axis} out of range: {value} (max {max})")]
    CoordinateOutOfRange {
        /// 轴名：`x` 或 `y`。
        axis: char,
        /// 调用方传入的原始值。
        value: u32,
        /// 允许的最大值，固定为 [`crate::input::codec::INPUT_COORD_MAX`]。
        max: u16,
    },
    /// 相对位移超出 `i16` 范围。
    #[error("relative movement {axis} out of range: {value}")]
    RelativeOutOfRange {
        /// 轴名：`dx` 或 `dy`。
        axis: &'static str,
        /// 调用方传入的原始值。
        value: i32,
    },
    /// 键盘事件的 VK 码为 0。
    ///
    /// Windows 没有定义 VK 0；把它发到 agent 侧只会产生一条无效的
    /// `SendInput`，所以编码阶段就拒绝。
    #[error("virtual key code must not be zero")]
    ZeroVirtualKey,
    /// 合批窗口不在允许区间。
    #[error("coalesce window {window_ms} ms is outside {min}..={max} ms")]
    WindowOutOfRange {
        /// 调用方传入的窗口长度，单位毫秒。
        window_ms: u64,
        /// 允许的最小窗口，单位毫秒。
        min: u64,
        /// 允许的最大窗口，单位毫秒。
        max: u64,
    },
    /// 合批事件上限不在允许区间。
    #[error("batch event limit {max_events} is outside 1..={hard_max}")]
    EventLimitOutOfRange {
        /// 调用方传入的上限。
        max_events: usize,
        /// 协议硬上限，见 [`crate::input::codec::INPUT_BATCH_MAX_EVENTS`]。
        hard_max: usize,
    },
}
