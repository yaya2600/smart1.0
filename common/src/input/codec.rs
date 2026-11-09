//! 2600 输入协议（`CommandInput`）的字节编解码。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md` §5「输入注入协议（命令号 2600）」。
//! 命令号定义见 `common/src/demon/commands.rs` 的 `CommandInput = 2600`。
//!
//! # 线上布局
//!
//! 所有多字节整数一律使用**大端（big-endian）**，总长可变：
//!
//! ```text
//! [seq u32][count u8][events...]
//!
//! event 1 = mouse_move_abs  [x u16][y u16]       坐标 0..65535
//! event 2 = mouse_button    [btn u8][down u8]    btn 1..5，down 0/1
//! event 3 = wheel           [delta i16]          单位 120
//! event 4 = key             [vk u16][down u8]    vk != 0，down 0/1
//! event 5 = text            [len u16][utf8]      len 为字节数，≤65535
//! event 6 = mouse_move_rel  [dx i16][dy i16]     v1 扩展，单位像素
//! ```
//!
//! # 为什么用大端
//!
//! 1. SmartLink 新增协议统一大端：UDP 数据报头（`screen/udp_header.rs`）和
//!    剪贴板长度字段都是大端，输入通道不另立一套。
//! 2. 大端就是网络字节序，抓包时多字节字段与十六进制阅读顺序一致，
//!    排查 `vk` / `delta` 这类两字节字段不用反着读。
//! 3. 协议同时服务 Windows 与 Linux agent，显式字节序比依赖主机序更稳。
//!
//! # 扩展说明
//!
//! `event 6`（相对鼠标移动）不在 v1 文档的原始事件表里，是 M4-I1 为
//! 「远程指针相对模式」补充的扩展。旧接收端读到未知标签会整批拒绝，
//! 因此发送端只有在双方都声明支持时才应使用该标签；绝对移动仍是主路径。
//!
//! 本模块只做「结构体 ↔ 字节」的纯函数转换与范围校验，不碰 socket、
//! 不碰时钟、不碰平台 API，便于 master、teamserver 与两个 agent 共用同一套单测。

use std::str;

use crate::input::error::InputError;

/// 单批最多事件数，单位「条」。
///
/// 出处：`docs/PLAN-SMARTLINK-V1.md` §5「最多 32 事件 / 批」。
/// 上限同时受线上 `count: u8` 约束，但 32 远小于 255，取两者更严格的一个，
/// 避免一批输入在 TCP 上排队过久导致操作手感发钝。
pub const INPUT_BATCH_MAX_EVENTS: usize = 32;

/// 一个 u32 在线上占用的字节数。
const WIRE_U32_BYTES: usize = 4;

/// 一个 u16 在线上占用的字节数。
const WIRE_U16_BYTES: usize = 2;

/// 一个 i16 在线上占用的字节数。
const WIRE_I16_BYTES: usize = 2;

/// 一个无符号单字节字段占用的字节数（事件标签、布尔位、鼠标键编号）。
const WIRE_U8_BYTES: usize = 1;

/// 鼠标坐标包含的轴数量：X、Y 两根。
const MOUSE_AXIS_COUNT: usize = 2;

/// 批次头长度：`seq u32` + `count u8`，单位字节。
pub const INPUT_BATCH_HEADER_LEN: usize = WIRE_U32_BYTES + WIRE_U8_BYTES;

/// `count` 字段在批次头内的偏移，单位字节。
const INPUT_COUNT_OFFSET: usize = WIRE_U32_BYTES;

/// 归一化坐标上限，取值 65535。
///
/// 出处：Windows `MOUSEEVENTF_ABSOLUTE` 原生使用 0..65535 的绝对坐标；
/// 协议直接沿用这个范围，Windows 侧可以零换算注入，Linux 侧再按实际
/// 分辨率换算成 `ABS_X/ABS_Y`，协议本身不用分叉。
pub const INPUT_COORD_MAX: u16 = u16::MAX;

/// 单个文本事件允许的最大 UTF-8 字节数，取值 65535。
///
/// 线上 `len` 是 `u16`，因此协议层面最多 65535 字节；超过时发送端必须
/// 拆成多条文本事件，不能静默截断（截断可能切坏多字节字符）。
pub const INPUT_TEXT_MAX_BYTES: usize = u16::MAX as usize;

/// 滚轮一格对应的增量，取值 120。
///
/// 出处：Windows `WHEEL_DELTA` 定义为 120，正数表示向上/向前滚动。
pub const INPUT_WHEEL_DELTA_UNIT: i16 = 120;

/// 事件标签：鼠标绝对移动。
pub const INPUT_EVENT_TAG_MOUSE_MOVE_ABSOLUTE: u8 = 1;

/// 事件标签：鼠标按键按下 / 抬起。
pub const INPUT_EVENT_TAG_MOUSE_BUTTON: u8 = 2;

/// 事件标签：滚轮。
pub const INPUT_EVENT_TAG_WHEEL: u8 = 3;

/// 事件标签：键盘按键按下 / 抬起。
pub const INPUT_EVENT_TAG_KEY: u8 = 4;

/// 事件标签：Unicode 文本输入。
pub const INPUT_EVENT_TAG_TEXT: u8 = 5;

/// 事件标签：鼠标相对移动（v1 文档之外的扩展）。
pub const INPUT_EVENT_TAG_MOUSE_MOVE_RELATIVE: u8 = 6;

/// 鼠标键线上编号：左键。
pub const INPUT_MOUSE_BUTTON_LEFT: u8 = 1;

/// 鼠标键线上编号：右键。
pub const INPUT_MOUSE_BUTTON_RIGHT: u8 = 2;

/// 鼠标键线上编号：中键（滚轮键）。
pub const INPUT_MOUSE_BUTTON_MIDDLE: u8 = 3;

/// 鼠标键线上编号：侧键 X1（Windows `XBUTTON1`）。
pub const INPUT_MOUSE_BUTTON_X1: u8 = 4;

/// 鼠标键线上编号：侧键 X2（Windows `XBUTTON2`）。
pub const INPUT_MOUSE_BUTTON_X2: u8 = 5;

/// 鼠标绝对移动事件体长度：`x u16` + `y u16`，单位字节。
const INPUT_MOUSE_MOVE_ABSOLUTE_BODY_LEN: usize = WIRE_U16_BYTES * MOUSE_AXIS_COUNT;

/// 鼠标相对移动事件体长度：`dx i16` + `dy i16`，单位字节。
const INPUT_MOUSE_MOVE_RELATIVE_BODY_LEN: usize = WIRE_I16_BYTES * MOUSE_AXIS_COUNT;

/// 鼠标按键事件体长度：`btn u8` + `down u8`，单位字节。
const INPUT_MOUSE_BUTTON_BODY_LEN: usize = WIRE_U8_BYTES * 2;

/// 滚轮事件体长度：`delta i16`，单位字节。
const INPUT_WHEEL_BODY_LEN: usize = WIRE_I16_BYTES;

/// 键盘事件体长度：`vk u16` + `down u8`，单位字节。
const INPUT_KEY_BODY_LEN: usize = WIRE_U16_BYTES + WIRE_U8_BYTES;

/// 文本事件长度字段本身的字节数：`len u16`。
const INPUT_TEXT_LEN_FIELD_LEN: usize = WIRE_U16_BYTES;

/// 鼠标按键。
///
/// 线上编号固定为 1..5，与 Windows `SendInput` 的 `MOUSEEVENTF_*` 习惯对齐：
/// 左、右、中、X1、X2。接收端遇到 0 或大于 5 的编号必须整批拒绝，
/// 不能默认成左键——那会造成「点错地方」这类难以排查的误操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum MouseButton {
    /// 左键，线上编号 1。
    Left = INPUT_MOUSE_BUTTON_LEFT,
    /// 右键，线上编号 2。
    Right = INPUT_MOUSE_BUTTON_RIGHT,
    /// 中键（滚轮键），线上编号 3。
    Middle = INPUT_MOUSE_BUTTON_MIDDLE,
    /// 侧键 X1，线上编号 4。
    X1 = INPUT_MOUSE_BUTTON_X1,
    /// 侧键 X2，线上编号 5。
    X2 = INPUT_MOUSE_BUTTON_X2,
}

impl MouseButton {
    /// 从线上编号还原鼠标键；未定义取值返回 `None`。
    ///
    /// 返回 `Option` 而不是默认值：未知编号说明对端协议版本不一致或
    /// 链路数据损坏，静默当成左键会注入错误操作。
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            INPUT_MOUSE_BUTTON_LEFT => Some(Self::Left),
            INPUT_MOUSE_BUTTON_RIGHT => Some(Self::Right),
            INPUT_MOUSE_BUTTON_MIDDLE => Some(Self::Middle),
            INPUT_MOUSE_BUTTON_X1 => Some(Self::X1),
            INPUT_MOUSE_BUTTON_X2 => Some(Self::X2),
            _ => None,
        }
    }

    /// 转成线上编号。
    pub const fn to_wire(self) -> u8 {
        self as u8
    }
}

/// 一条输入事件。
///
/// 事件顺序即注入顺序：同一批内先出现的事件先被 agent 应用。
/// 所有字段都已经过类型收敛（坐标是 `u16`、位移是 `i16`），
/// 需要从更宽的整数构造时用本枚举的构造函数做范围校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// 鼠标绝对移动，坐标为 0..65535 的归一化值。
    MouseMoveAbsolute {
        /// 归一化 X 坐标，0 表示最左，65535 表示最右。
        x: u16,
        /// 归一化 Y 坐标，0 表示最上，65535 表示最下。
        y: u16,
    },
    /// 鼠标相对移动，单位像素（v1 文档之外的扩展）。
    MouseMoveRelative {
        /// 水平位移，正数向右；单位像素。
        dx: i16,
        /// 垂直位移，正数向下；单位像素。
        dy: i16,
    },
    /// 鼠标按键按下或抬起。
    MouseButton {
        /// 哪个键。
        button: MouseButton,
        /// `true` 表示按下，`false` 表示抬起。
        down: bool,
    },
    /// 滚轮滚动，单位为 Windows `WHEEL_DELTA`（120）。
    Wheel {
        /// 滚动增量；正数向上/向前，一格为 120。
        delta: i16,
    },
    /// 键盘按键按下或抬起，键码使用 Windows VK。
    Key {
        /// Windows 虚拟键码；0 不是合法键码，编码与解码都会拒绝。
        vk: u16,
        /// `true` 表示按下，`false` 表示抬起。
        down: bool,
    },
    /// Unicode 文本输入，用于输入法或非 ASCII 字符。
    Text {
        /// 要注入的文本；UTF-8 字节数不得超过 65535。
        text: String,
    },
}

impl InputEvent {
    /// 构造一个鼠标绝对移动事件，并校验坐标范围。
    ///
    /// 参数用 `u32` 是为了让调用方把屏幕坐标换算结果直接传进来；
    /// 超过 [`INPUT_COORD_MAX`] 返回 [`InputError::CoordinateOutOfRange`]，
    /// 不做饱和截断——截断会把点击落到屏幕边缘。
    pub fn mouse_move_absolute(x: u32, y: u32) -> Result<Self, InputError> {
        let x = u16::try_from(x).map_err(|_| InputError::CoordinateOutOfRange {
            axis: 'x',
            value: x,
            max: INPUT_COORD_MAX,
        })?;
        let y = u16::try_from(y).map_err(|_| InputError::CoordinateOutOfRange {
            axis: 'y',
            value: y,
            max: INPUT_COORD_MAX,
        })?;
        Ok(Self::MouseMoveAbsolute { x, y })
    }

    /// 构造一个鼠标相对移动事件，并校验位移范围。
    ///
    /// 参数用 `i32` 是为了让调用方把两次采样坐标的差值直接传进来；
    /// 超出 `i16` 范围返回 [`InputError::RelativeOutOfRange`]。
    /// 一帧内位移超过 ±32767 像素时可拆成多条事件。
    pub fn mouse_move_relative(dx: i32, dy: i32) -> Result<Self, InputError> {
        let dx = i16::try_from(dx)
            .map_err(|_| InputError::RelativeOutOfRange { axis: "dx", value: dx })?;
        let dy = i16::try_from(dy)
            .map_err(|_| InputError::RelativeOutOfRange { axis: "dy", value: dy })?;
        Ok(Self::MouseMoveRelative { dx, dy })
    }

    /// 构造一个键盘事件，并拒绝 VK 0。
    pub fn key(vk: u16, down: bool) -> Result<Self, InputError> {
        if vk == 0 {
            return Err(InputError::ZeroVirtualKey);
        }
        Ok(Self::Key { vk, down })
    }

    /// 构造一个文本事件，并校验 UTF-8 字节数上限。
    pub fn text(text: impl Into<String>) -> Result<Self, InputError> {
        let text = text.into();
        validate_text_len(text.len())?;
        Ok(Self::Text { text })
    }

    /// 该事件是否是「抬起 / 释放」语义。
    ///
    /// 合批截断与断线全释放都依赖这个判断：释放事件绝不能因为
    /// 批次超限被丢掉，否则目标机会一直按着某个键或鼠标键。
    pub fn is_release(&self) -> bool {
        match self {
            Self::Key { down, .. } | Self::MouseButton { down, .. } => !*down,
            Self::MouseMoveAbsolute { .. }
            | Self::MouseMoveRelative { .. }
            | Self::Wheel { .. }
            | Self::Text { .. } => false,
        }
    }

    /// 该事件是否是鼠标移动（绝对或相对）。
    ///
    /// 合批时鼠标移动属于最低保留优先级：超限时优先丢最早的移动，
    /// 保留最新的指针位置与所有按键事件。
    pub fn is_pointer_move(&self) -> bool {
        matches!(self, Self::MouseMoveAbsolute { .. } | Self::MouseMoveRelative { .. })
    }
}

/// 一批输入事件。
///
/// `seq` 由发送端维护，同一输入会话内单调递增，接收端用它丢弃重复批次
/// 或识别乱序（TCP 本身保序，但重连后序号可能回绕，保留字段便于排查）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputBatch {
    /// 批次序号，同一会话内单调递增；由 master 侧分配。
    pub seq: u32,
    /// 事件列表，顺序即注入顺序；至少一条，最多 [`INPUT_BATCH_MAX_EVENTS`] 条。
    pub events: Vec<InputEvent>,
}

impl InputBatch {
    /// 构造一批输入事件；不做校验，校验发生在 [`encode`]。
    pub fn new(seq: u32, events: Vec<InputEvent>) -> Self {
        Self { seq, events }
    }
}

/// 校验文本长度是否落在协议上限内。
fn validate_text_len(len: usize) -> Result<(), InputError> {
    if len > INPUT_TEXT_MAX_BYTES {
        return Err(InputError::TextTooLong { len, max: INPUT_TEXT_MAX_BYTES });
    }
    Ok(())
}

/// 把一批输入事件编码成 2600 命令载荷。
///
/// 编码前执行全部可校验项：事件数 1..=32、键盘 VK 非 0、文本长度 ≤65535。
/// 坐标与相对位移由 [`InputEvent`] 的字段类型或构造函数保证范围，
/// 因此这里不再重复做无意义的宽整数检查。
///
/// 错误变体：
/// - [`InputError::EmptyBatch`]：事件数为 0；
/// - [`InputError::TooManyEvents`]：超过 32 条；
/// - [`InputError::ZeroVirtualKey`]：键盘事件 VK 为 0；
/// - [`InputError::TextTooLong`]：单个文本事件超过 65535 字节。
pub fn encode(batch: &InputBatch) -> Result<Vec<u8>, InputError> {
    if batch.events.is_empty() {
        return Err(InputError::EmptyBatch);
    }
    if batch.events.len() > INPUT_BATCH_MAX_EVENTS {
        return Err(InputError::TooManyEvents {
            count: batch.events.len(),
            max: INPUT_BATCH_MAX_EVENTS,
        });
    }

    let count = u8::try_from(batch.events.len()).map_err(|_| InputError::TooManyEvents {
        count: batch.events.len(),
        max: INPUT_BATCH_MAX_EVENTS,
    })?;

    let mut out = Vec::new();
    out.extend_from_slice(&batch.seq.to_be_bytes());
    out.push(count);
    for event in &batch.events {
        encode_event(event, &mut out)?;
    }
    Ok(out)
}

/// 编码单条事件；返回的错误直接透传给 [`encode`]。
fn encode_event(event: &InputEvent, out: &mut Vec<u8>) -> Result<(), InputError> {
    match event {
        InputEvent::MouseMoveAbsolute { x, y } => {
            out.push(INPUT_EVENT_TAG_MOUSE_MOVE_ABSOLUTE);
            out.extend_from_slice(&x.to_be_bytes());
            out.extend_from_slice(&y.to_be_bytes());
        }
        InputEvent::MouseMoveRelative { dx, dy } => {
            out.push(INPUT_EVENT_TAG_MOUSE_MOVE_RELATIVE);
            out.extend_from_slice(&dx.to_be_bytes());
            out.extend_from_slice(&dy.to_be_bytes());
        }
        InputEvent::MouseButton { button, down } => {
            out.push(INPUT_EVENT_TAG_MOUSE_BUTTON);
            out.push(button.to_wire());
            out.push(u8::from(*down));
        }
        InputEvent::Wheel { delta } => {
            out.push(INPUT_EVENT_TAG_WHEEL);
            out.extend_from_slice(&delta.to_be_bytes());
        }
        InputEvent::Key { vk, down } => {
            if *vk == 0 {
                return Err(InputError::ZeroVirtualKey);
            }
            out.push(INPUT_EVENT_TAG_KEY);
            out.extend_from_slice(&vk.to_be_bytes());
            out.push(u8::from(*down));
        }
        InputEvent::Text { text } => {
            validate_text_len(text.len())?;
            let len = u16::try_from(text.len()).map_err(|_| InputError::TextTooLong {
                len: text.len(),
                max: INPUT_TEXT_MAX_BYTES,
            })?;
            out.push(INPUT_EVENT_TAG_TEXT);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(text.as_bytes());
        }
    }
    Ok(())
}

/// 从 2600 命令载荷解码出一批输入事件。
///
/// 解码是严格的：批次头长度、事件数上限、事件体长度、尾部多余字节、
/// 未知标签、未知鼠标键、非 0/1 布尔字节、VK 0、非法 UTF-8 全部拒绝，
/// 不做「跳过坏事件继续解析」的容错——那会让后续字节错位，
/// 把下一条命令当成输入事件注入。
pub fn decode(bytes: &[u8]) -> Result<InputBatch, InputError> {
    if bytes.len() < INPUT_BATCH_HEADER_LEN {
        return Err(InputError::TooShort { needed: INPUT_BATCH_HEADER_LEN, actual: bytes.len() });
    }

    let seq_bytes: [u8; WIRE_U32_BYTES] = bytes
        .get(..WIRE_U32_BYTES)
        .and_then(|slice| slice.try_into().ok())
        .ok_or(InputError::TooShort { needed: INPUT_BATCH_HEADER_LEN, actual: bytes.len() })?;
    let seq = u32::from_be_bytes(seq_bytes);

    let count_byte = *bytes
        .get(INPUT_COUNT_OFFSET)
        .ok_or(InputError::TooShort { needed: INPUT_BATCH_HEADER_LEN, actual: bytes.len() })?;
    let count = usize::from(count_byte);

    if count == 0 {
        return Err(InputError::EmptyBatch);
    }
    if count > INPUT_BATCH_MAX_EVENTS {
        return Err(InputError::TooManyEvents { count, max: INPUT_BATCH_MAX_EVENTS });
    }

    let mut pos = INPUT_BATCH_HEADER_LEN;
    let mut events = Vec::with_capacity(count);
    for _ in 0..count {
        let Some(&tag) = bytes.get(pos) else {
            return Err(InputError::EventCountMismatch { declared: count, decoded: events.len() });
        };
        pos += WIRE_U8_BYTES;
        events.push(decode_event(tag, bytes, &mut pos)?);
    }

    if pos != bytes.len() {
        return Err(InputError::TrailingBytes { remaining: bytes.len() - pos });
    }

    Ok(InputBatch { seq, events })
}

/// 解码单条事件体，推进 `pos`。
///
/// 每个分支先按「事件体应有长度」一次性取出完整切片，再在切片内解析。
/// 这样截断错误里的 `needed` 是整条事件体长度（如键盘 3 字节），
/// 而不是某个字段的局部长度，便于发送端判断差了多少。
fn decode_event(tag: u8, bytes: &[u8], pos: &mut usize) -> Result<InputEvent, InputError> {
    match tag {
        INPUT_EVENT_TAG_MOUSE_MOVE_ABSOLUTE => {
            let body = take_body(bytes, pos, INPUT_MOUSE_MOVE_ABSOLUTE_BODY_LEN, tag)?;
            let x = u16::from_be_bytes([body[0], body[1]]);
            let y = u16::from_be_bytes([body[2], body[3]]);
            Ok(InputEvent::MouseMoveAbsolute { x, y })
        }
        INPUT_EVENT_TAG_MOUSE_MOVE_RELATIVE => {
            let body = take_body(bytes, pos, INPUT_MOUSE_MOVE_RELATIVE_BODY_LEN, tag)?;
            let dx = i16::from_be_bytes([body[0], body[1]]);
            let dy = i16::from_be_bytes([body[2], body[3]]);
            Ok(InputEvent::MouseMoveRelative { dx, dy })
        }
        INPUT_EVENT_TAG_MOUSE_BUTTON => {
            let body = take_body(bytes, pos, INPUT_MOUSE_BUTTON_BODY_LEN, tag)?;
            let button =
                MouseButton::from_wire(body[0]).ok_or(InputError::UnknownMouseButton(body[0]))?;
            let down = parse_down_byte(body[1], "mouse_button.down")?;
            Ok(InputEvent::MouseButton { button, down })
        }
        INPUT_EVENT_TAG_WHEEL => {
            let body = take_body(bytes, pos, INPUT_WHEEL_BODY_LEN, tag)?;
            let delta = i16::from_be_bytes([body[0], body[1]]);
            Ok(InputEvent::Wheel { delta })
        }
        INPUT_EVENT_TAG_KEY => {
            let body = take_body(bytes, pos, INPUT_KEY_BODY_LEN, tag)?;
            let vk = u16::from_be_bytes([body[0], body[1]]);
            if vk == 0 {
                return Err(InputError::ZeroVirtualKey);
            }
            let down = parse_down_byte(body[2], "key.down")?;
            Ok(InputEvent::Key { vk, down })
        }
        INPUT_EVENT_TAG_TEXT => {
            // 文本事件是变长体：长度字段本身先取出，再按声明长度取正文。
            let body_start = *pos;
            let len_body = take_body(bytes, pos, INPUT_TEXT_LEN_FIELD_LEN, tag)?;
            let text_len = usize::from(u16::from_be_bytes([len_body[0], len_body[1]]));
            let remaining = bytes.len().saturating_sub(*pos);
            if remaining < text_len {
                return Err(InputError::IncompleteEvent {
                    tag,
                    needed: INPUT_TEXT_LEN_FIELD_LEN + text_len,
                    remaining: bytes.len() - body_start,
                });
            }
            let text_bytes = take_body(bytes, pos, text_len, tag)?;
            let text = str::from_utf8(text_bytes).map_err(|_| InputError::InvalidUtf8)?.to_string();
            Ok(InputEvent::Text { text })
        }
        _ => Err(InputError::UnknownEventTag(tag)),
    }
}

/// 从 `pos` 处取出 `needed` 字节并推进 `pos`；不足时报事件体截断。
fn take_body<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    needed: usize,
    tag: u8,
) -> Result<&'a [u8], InputError> {
    let remaining = bytes.len().saturating_sub(*pos);
    if remaining < needed {
        return Err(InputError::IncompleteEvent { tag, needed, remaining });
    }
    let end = *pos + needed;
    let slice = &bytes[*pos..end];
    *pos = end;
    Ok(slice)
}

/// 解析一个 0/1 布尔字节；其他取值报 [`InputError::InvalidBoolean`]。
fn parse_down_byte(value: u8, field: &'static str) -> Result<bool, InputError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(InputError::InvalidBoolean { field, value: other }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 编码 `seq=0x01020304`、单条 A 键按下的精确字节，锁定大端布局。
    #[test]
    fn encode_key_event_has_expected_big_endian_layout() {
        let batch = InputBatch::new(0x0102_0304, vec![InputEvent::Key { vk: 0x41, down: true }]);
        let bytes = encode(&batch).expect("编码应成功");
        assert_eq!(bytes, vec![0x01, 0x02, 0x03, 0x04, 0x01, 0x04, 0x00, 0x41, 0x01]);
    }

    /// 所有事件类型、边界值与中文文本都能往返。
    #[test]
    fn all_event_variants_round_trip() {
        let batch = InputBatch::new(
            u32::MAX,
            vec![
                InputEvent::mouse_move_absolute(0, u32::from(INPUT_COORD_MAX)).expect("坐标合法"),
                InputEvent::mouse_move_relative(-32_768, 32_767).expect("位移合法"),
                InputEvent::MouseButton { button: MouseButton::Right, down: true },
                InputEvent::MouseButton { button: MouseButton::X2, down: false },
                InputEvent::Wheel { delta: -INPUT_WHEEL_DELTA_UNIT },
                InputEvent::key(0xA5, true).expect("VK 合法"),
                InputEvent::text("中文 abc").expect("文本合法"),
            ],
        );
        let bytes = encode(&batch).expect("编码应成功");
        let decoded = decode(&bytes).expect("解码应成功");
        assert_eq!(decoded, batch);
    }

    /// 空文本事件允许存在，往返后仍是空串。
    #[test]
    fn empty_text_round_trips() {
        let batch = InputBatch::new(1, vec![InputEvent::text("").expect("空文本合法")]);
        let bytes = encode(&batch).expect("编码应成功");
        assert_eq!(decode(&bytes).expect("解码应成功"), batch);
    }

    /// 文本长度恰好等于上限时允许编码。
    #[test]
    fn max_length_text_round_trips() {
        let text = "a".repeat(INPUT_TEXT_MAX_BYTES);
        let batch = InputBatch::new(2, vec![InputEvent::text(text).expect("上限内文本合法")]);
        let bytes = encode(&batch).expect("编码应成功");
        assert_eq!(decode(&bytes).expect("解码应成功"), batch);
    }

    /// 超过文本上限的构造与编码都要报错。
    #[test]
    fn oversized_text_is_rejected() {
        let text = "a".repeat(INPUT_TEXT_MAX_BYTES + 1);
        assert!(matches!(InputEvent::text(text.clone()), Err(InputError::TextTooLong { .. })));
        let batch = InputBatch::new(3, vec![InputEvent::Text { text }]);
        assert!(matches!(encode(&batch), Err(InputError::TextTooLong { .. })));
    }

    /// 空批次不算合法批次。
    #[test]
    fn empty_batch_is_rejected() {
        assert!(matches!(encode(&InputBatch::new(0, Vec::new())), Err(InputError::EmptyBatch)));
        assert!(matches!(decode(&[0, 0, 0, 0, 0]), Err(InputError::EmptyBatch)));
    }

    /// 事件数超过 32 时编码与解码都拒绝。
    #[test]
    fn too_many_events_are_rejected() {
        let events = (1..=33u16).map(|vk| InputEvent::key(vk, true).expect("VK 合法")).collect();
        assert!(matches!(
            encode(&InputBatch::new(0, events)),
            Err(InputError::TooManyEvents { count: 33, max: 32 })
        ));
        assert!(matches!(
            decode(&[0, 0, 0, 0, 33]),
            Err(InputError::TooManyEvents { count: 33, max: 32 })
        ));
    }

    /// 批次头不足 5 字节时报 `TooShort`。
    #[test]
    fn short_header_is_rejected() {
        assert!(matches!(decode(&[0, 0, 0]), Err(InputError::TooShort { needed: 5, actual: 3 })));
    }

    /// `count` 大于实际事件数时报 `EventCountMismatch`。
    #[test]
    fn declared_count_larger_than_body_is_rejected() {
        // count=2，但只有一条完整的 A 键事件。
        let bytes = [0, 0, 0, 1, 2, 4, 0, 0x41, 1];
        assert!(matches!(
            decode(&bytes),
            Err(InputError::EventCountMismatch { declared: 2, decoded: 1 })
        ));
    }

    /// 事件解析完后还有字节时报 `TrailingBytes`。
    #[test]
    fn trailing_bytes_are_rejected() {
        let mut bytes =
            encode(&InputBatch::new(1, vec![InputEvent::key(0x41, true).expect("VK 合法")]))
                .expect("编码应成功");
        bytes.push(0);
        assert!(matches!(decode(&bytes), Err(InputError::TrailingBytes { remaining: 1 })));
    }

    /// 未定义事件标签被拒绝。
    #[test]
    fn unknown_event_tag_is_rejected() {
        assert!(matches!(decode(&[0, 0, 0, 0, 1, 9]), Err(InputError::UnknownEventTag(9))));
    }

    /// 未定义鼠标键编号被拒绝。
    #[test]
    fn unknown_mouse_button_is_rejected() {
        assert!(matches!(
            decode(&[0, 0, 0, 0, 1, 2, 9, 1]),
            Err(InputError::UnknownMouseButton(9))
        ));
    }

    /// 布尔字节不是 0/1 时被拒绝，键盘和鼠标都要覆盖。
    #[test]
    fn invalid_boolean_is_rejected() {
        assert!(matches!(
            decode(&[0, 0, 0, 0, 1, 4, 0, 0x41, 2]),
            Err(InputError::InvalidBoolean { field: "key.down", value: 2 })
        ));
        assert!(matches!(
            decode(&[0, 0, 0, 0, 1, 2, 1, 7]),
            Err(InputError::InvalidBoolean { field: "mouse_button.down", value: 7 })
        ));
    }

    /// 事件体被截断时给出需要的字节数与剩余字节数。
    #[test]
    fn truncated_event_body_is_rejected() {
        // 键盘事件需要 3 字节体，只给了 vk 的低字节。
        assert!(matches!(
            decode(&[0, 0, 0, 0, 1, 4, 0]),
            Err(InputError::IncompleteEvent { tag: 4, needed: 3, remaining: 1 })
        ));
    }

    /// 文本事件的 UTF-8 校验生效。
    #[test]
    fn invalid_utf8_text_is_rejected() {
        assert!(matches!(decode(&[0, 0, 0, 0, 1, 5, 0, 1, 0xFF]), Err(InputError::InvalidUtf8)));
    }

    /// VK 0 在构造、编码、解码三个阶段都被拒绝。
    #[test]
    fn zero_virtual_key_is_rejected() {
        assert!(matches!(InputEvent::key(0, true), Err(InputError::ZeroVirtualKey)));
        assert!(matches!(
            encode(&InputBatch::new(0, vec![InputEvent::Key { vk: 0, down: true }])),
            Err(InputError::ZeroVirtualKey)
        ));
        assert!(matches!(decode(&[0, 0, 0, 0, 1, 4, 0, 0, 1]), Err(InputError::ZeroVirtualKey)));
    }

    /// 绝对坐标越界在构造函数处拒绝。
    #[test]
    fn absolute_coordinate_out_of_range_is_rejected() {
        assert!(matches!(
            InputEvent::mouse_move_absolute(u32::from(INPUT_COORD_MAX) + 1, 0),
            Err(InputError::CoordinateOutOfRange { axis: 'x', .. })
        ));
        assert!(matches!(
            InputEvent::mouse_move_absolute(0, u32::from(INPUT_COORD_MAX) + 1),
            Err(InputError::CoordinateOutOfRange { axis: 'y', .. })
        ));
    }

    /// 相对位移越界在构造函数处拒绝。
    #[test]
    fn relative_movement_out_of_range_is_rejected() {
        assert!(matches!(
            InputEvent::mouse_move_relative(i32::from(i16::MIN) - 1, 0),
            Err(InputError::RelativeOutOfRange { axis: "dx", .. })
        ));
        assert!(matches!(
            InputEvent::mouse_move_relative(0, i32::from(i16::MAX) + 1),
            Err(InputError::RelativeOutOfRange { axis: "dy", .. })
        ));
    }
}
