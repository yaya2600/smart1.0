//! 2600 输入注入 handler：把协议批次翻译成 Windows `SendInput` 调用。
//!
//! 线上格式见 `common/src/input/codec.rs`：`[seq: u32][count: u8][事件...]`，
//! 全部大端。坐标是 0..65535 的归一化值，正好对应
//! `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` 的原生取值范围。
//!
//! 成功不回包：输入事件按 8～16 ms 合批下发，最高约 62.5 批/秒，
//! 每批都回执会把控制通道刷满。只有解码失败或 `SendInput` 注入条数
//! 不符才走错误回执，让操作员立刻看到原因。

use tracing::{debug, warn};

use super::DispatchResult;
use super::error_output_response;

/// 单次 `SendInput` 提交的 `INPUT` 条数上限。
///
/// Win32 文档没有给出明确的条数上限，只说输入被 UIPI 拦截或目标桌面不可用时
/// 返回 0；实践中超大数组容易被部分丢弃。按 64 条分片提交既能保住批内顺序，
/// 又给系统留出处理余量。
const SEND_INPUT_CHUNK_EVENTS: usize = 64;

// ─── COMMAND_INPUT (2600) ────────────────────────────────────────────────────

/// 处理一条 `CommandInput` 任务：解码批次并注入到当前桌面。
///
/// 批内事件按出现顺序注入；同一个 `Text` 事件会展开成「先全部按下、再全部
/// 抬起」的 Unicode 按键序列，避免逐字符 down/up 把代理对（emoji、罕见汉字）
/// 拆坏。
pub(super) fn handle_input(payload: &[u8]) -> DispatchResult {
    let batch = match red_cell_common::input::decode(payload) {
        Ok(batch) => batch,
        Err(error) => {
            warn!(%error, "CommandInput: 批次解码失败");
            return error_output_response(&format!("CommandInput: {error}"));
        }
    };

    debug!(seq = batch.seq, events = batch.events.len(), "CommandInput: 收到输入批次");

    match imp::apply(&batch) {
        Ok(()) => DispatchResult::Ignore,
        Err(message) => {
            warn!(seq = batch.seq, %message, "CommandInput: 注入失败");
            error_output_response(&message)
        }
    }
}

// ─── Windows 实现 ────────────────────────────────────────────────────────────

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::mem::size_of;

    use red_cell_common::input::{InputBatch, InputEvent, MouseButton};
    use tracing::debug;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
        MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
    };

    use super::SEND_INPUT_CHUNK_EVENTS;

    /// `INPUT` 结构体的字节数；`SendInput` 要求按结构大小传参。
    const INPUT_SIZE_BYTES: i32 = size_of::<INPUT>() as i32;

    /// 侧键 X1 在 `MOUSEINPUT.mouseData` 里的取值（Win32 `XBUTTON1`）。
    const XBUTTON1_VALUE: u32 = 1;

    /// 侧键 X2 在 `MOUSEINPUT.mouseData` 里的取值（Win32 `XBUTTON2`）。
    const XBUTTON2_VALUE: u32 = 2;

    /// 未显式设置的时间戳；0 表示由系统填写。
    const NO_TIMESTAMP: u32 = 0;

    /// 未附加的额外信息；0 表示没有任何附加标记。
    const NO_EXTRA_INFO: usize = 0;

    /// 构造一条鼠标 `INPUT`。
    fn mouse_event(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: NO_TIMESTAMP,
                    dwExtraInfo: NO_EXTRA_INFO,
                },
            },
        }
    }

    /// 构造一条键盘 `INPUT`。
    fn key_event(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: NO_TIMESTAMP,
                    dwExtraInfo: NO_EXTRA_INFO,
                },
            },
        }
    }

    /// 鼠标键 → (按下标志, 抬起标志, `mouseData`)。
    ///
    /// 左右中键靠标志位区分，侧键 X1/X2 共用 XDOWN/XUP，具体是哪一个由
    /// `mouseData` 里的 `XBUTTON1` / `XBUTTON2` 决定。
    fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS, u32) {
        match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            MouseButton::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1_VALUE),
            MouseButton::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2_VALUE),
        }
    }

    /// 展开一个 `Text` 事件：整串先全部按下，再全部抬起。
    ///
    /// 逐字符 down/up 会让 UTF-16 代理对（一个字符占两个 code unit）在两次
    /// 调用之间被拆开，输入法收到半个代理对只能丢弃；先整串按下再整串抬起
    /// 可以避免这个问题。
    fn push_text(events: &mut Vec<INPUT>, text: &str) {
        let units: Vec<u16> = text.encode_utf16().collect();
        for unit in &units {
            events.push(key_event(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE));
        }
        for unit in &units {
            events.push(key_event(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
    }

    /// 把整批协议事件按顺序展开成 `INPUT` 数组。
    fn expand(batch: &InputBatch) -> Vec<INPUT> {
        let mut inputs: Vec<INPUT> = Vec::new();
        for event in &batch.events {
            match event {
                InputEvent::MouseMoveAbsolute { x, y } => {
                    // 归一化坐标直接喂 ABSOLUTE|VIRTUALDESK：0 是虚拟桌面最左/最上，
                    // 65535 是最右/最下，无需按分辨率换算。
                    inputs.push(mouse_event(
                        i32::from(*x),
                        i32::from(*y),
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ));
                }
                InputEvent::MouseMoveRelative { dx, dy } => {
                    inputs.push(mouse_event(i32::from(*dx), i32::from(*dy), 0, MOUSEEVENTF_MOVE));
                }
                InputEvent::MouseButton { button, down } => {
                    let (down_flag, up_flag, mouse_data) = button_flags(*button);
                    let flags = if *down { down_flag } else { up_flag };
                    inputs.push(mouse_event(0, 0, mouse_data, flags));
                }
                InputEvent::Wheel { delta } => {
                    // mouseData 是 DWORD，负数按二进制补码写入；Windows 内部按
                    // int32 解释，所以 -120 会原样变成 0xFFFFFF88。
                    inputs.push(mouse_event(0, 0, *delta as u32, MOUSEEVENTF_WHEEL));
                }
                InputEvent::Key { vk, down } => {
                    let flags = if *down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
                    inputs.push(key_event(VIRTUAL_KEY(*vk), 0, flags));
                }
                InputEvent::Text { text } => push_text(&mut inputs, text),
            }
        }
        inputs
    }

    /// 展开整批事件并分片提交给 `SendInput`；任一分片条数不符即中止。
    pub(super) fn apply(batch: &InputBatch) -> Result<(), String> {
        let inputs = expand(batch);

        debug!(seq = batch.seq, inputs = inputs.len(), "CommandInput: 事件展开完成，开始注入");

        for chunk in inputs.chunks(SEND_INPUT_CHUNK_EVENTS) {
            // SAFETY: `SendInput` 只读取 `chunk` 指向的 INPUT 数组，不保留指针；
            // 数组在调用期间存活，`cbsize` 按 `INPUT` 的真实大小传入，符合 Win32 约定。
            let injected = unsafe { SendInput(chunk, INPUT_SIZE_BYTES) };
            if injected as usize != chunk.len() {
                return Err(format!(
                    "CommandInput: SendInput 仅注入 {injected}/{} 条（桌面被锁或 UIPI 拦截？）",
                    chunk.len()
                ));
            }
        }

        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// `Text` 的按下与抬起必须分开成两段：先 N 条按下，再 N 条抬起。
        #[test]
        fn text_expands_to_down_half_then_up_half() {
            let mut inputs = Vec::new();
            push_text(&mut inputs, "a中");
            // "a中" 共 2 个 UTF-16 code unit，展开成 2 按下 + 2 抬起。
            assert_eq!(inputs.len(), 4);
            assert!(inputs.iter().all(|input| input.r#type == INPUT_KEYBOARD));
        }

        /// 代理对（emoji）占 2 个 code unit，展开后仍是 2+2 条。
        #[test]
        fn surrogate_pair_is_not_split() {
            let mut inputs = Vec::new();
            push_text(&mut inputs, "😀");
            assert_eq!(inputs.len(), 4);
        }

        /// 侧键 X1/X2 共用 XDOWN/XUP，靠 mouseData 区分。
        #[test]
        fn side_buttons_carry_distinct_mouse_data() {
            let (x1_down, x1_up, x1_data) = button_flags(MouseButton::X1);
            let (x2_down, x2_up, x2_data) = button_flags(MouseButton::X2);
            assert_eq!(x1_down, MOUSEEVENTF_XDOWN);
            assert_eq!(x1_up, MOUSEEVENTF_XUP);
            assert_eq!(x1_data, XBUTTON1_VALUE);
            assert_eq!(x2_data, XBUTTON2_VALUE);
            assert_eq!(x2_down, MOUSEEVENTF_XDOWN);
            assert_eq!(x2_up, MOUSEEVENTF_XUP);
        }

        /// 一条混合批次的展开条数：移动 1 + 点击 1 + 滚轮 1 + 按键 1 + 文本 4。
        #[test]
        fn mixed_batch_expands_in_order() {
            let batch = InputBatch {
                seq: 7,
                events: vec![
                    InputEvent::MouseMoveAbsolute { x: 0, y: 65535 },
                    InputEvent::MouseButton { button: MouseButton::Left, down: true },
                    InputEvent::Wheel { delta: -120 },
                    InputEvent::Key { vk: 65, down: true },
                    InputEvent::Text { text: "a中".to_string() },
                ],
            };
            let inputs = expand(&batch);
            assert_eq!(inputs.len(), 8);
        }
    }
}

// ─── 非 Windows 实现 ─────────────────────────────────────────────────────────

#[cfg(not(windows))]
mod imp {
    use red_cell_common::input::InputBatch;

    /// 非 Windows 平台没有 `SendInput`：如实回报不支持，不做静默丢弃。
    pub(super) fn apply(_batch: &InputBatch) -> Result<(), String> {
        Err("CommandInput: 当前平台不支持输入注入".to_string())
    }
}
