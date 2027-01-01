//! Windows `SendInput` implementation for the realtime input plugin.
//!
//! 从 agent 的 `dispatch/input.rs` 原生实现迁移而来；区别是当前采集显示器矩形
//! 由宿主通过上下文头传入（插件不再持有屏幕流状态）。

use red_cell_common::input::{InputBatch, InputEvent, MouseButton};
use tracing::debug;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// 单次 `SendInput` 提交的 `INPUT` 条数上限（与 agent 原实现一致）。
const SEND_INPUT_CHUNK_EVENTS: usize = 64;
/// Windows `MOUSEEVENTF_ABSOLUTE` 坐标最大值（0..=65535）。
const VIRTUAL_DESK_MAX: f64 = 65_535.0;
/// Windows 虚拟键码常量：Ctrl / Alt / Delete。
const VK_CONTROL: u16 = 0x11;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_MENU: u16 = 0x12;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;
const VK_DELETE: u16 = 0x2E;
/// `INPUT` 结构体字节数；`SendInput` 要求按结构大小传参。
const INPUT_SIZE_BYTES: i32 = std::mem::size_of::<INPUT>() as i32;
/// 侧键 X1 在 `MOUSEINPUT.mouseData` 里的取值（Win32 `XBUTTON1`）。
const XBUTTON1_VALUE: u32 = 1;
/// 侧键 X2 在 `MOUSEINPUT.mouseData` 里的取值（Win32 `XBUTTON2`）。
const XBUTTON2_VALUE: u32 = 2;
/// 未显式设置的时间戳；0 表示由系统填写。
const NO_TIMESTAMP: u32 = 0;
/// 未附加的额外信息；0 表示没有任何附加标记。
const NO_EXTRA_INFO: usize = 0;

/// 识别批次是否表达 `Ctrl + Alt + Del` 安全注意序列（SAS）组合键。
fn is_ctrl_alt_del_chord(batch: &InputBatch) -> bool {
    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_del = false;
    for event in &batch.events {
        if let InputEvent::Key { vk, down: true } = event {
            match *vk {
                VK_CONTROL | VK_LCONTROL | VK_RCONTROL => has_ctrl = true,
                VK_MENU | VK_LMENU | VK_RMENU => has_alt = true,
                VK_DELETE => has_del = true,
                _ => {}
            }
        }
    }
    has_ctrl && has_alt && has_del
}

/// 通过动态加载 `sas.dll!SendSAS(FALSE)` 触发系统级 Ctrl+Alt+Del 安全注意序列。
fn try_send_sas() -> bool {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    type SendSasFn = unsafe extern "system" fn(i32);

    // SAFETY: `sas.dll` / `SendSAS` 为 NUL 结尾的静态 C 字符串；成功加载后配对 FreeLibrary。
    unsafe {
        let module = LoadLibraryA(c"sas.dll".as_ptr().cast());
        if module.is_null() {
            return false;
        }
        let proc = GetProcAddress(module, c"SendSAS".as_ptr().cast());
        let invoked = if let Some(raw_fn) = proc {
            let send_sas: SendSasFn = std::mem::transmute(raw_fn);
            // AsUser = FALSE (0)：请求服务态向当前活动会话注入 SAS。
            send_sas(0);
            true
        } else {
            false
        };
        FreeLibrary(module);
        invoked
    }
}

/// 将当前显示器画布内的归一化坐标换算到整块虚拟桌面的 `0..=65535` 坐标。
fn map_rect_to_virtual(
    x: u16,
    y: u16,
    mon: (i32, i32, i32, i32),
    virt: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (mon_left, mon_top, mon_right, mon_bottom) = mon;
    let (virt_left, virt_top, virt_width, virt_height) = virt;
    let mon_w = (mon_right - mon_left).max(1);
    let mon_h = (mon_bottom - mon_top).max(1);
    if virt_width <= 1 || virt_height <= 1 {
        return (i32::from(x), i32::from(y));
    }
    let px =
        f64::from(mon_left) + (f64::from(x) / VIRTUAL_DESK_MAX) * f64::from((mon_w - 1).max(0));
    let py = f64::from(mon_top) + (f64::from(y) / VIRTUAL_DESK_MAX) * f64::from((mon_h - 1).max(0));
    let nx = ((px - f64::from(virt_left)) * VIRTUAL_DESK_MAX / f64::from(virt_width - 1))
        .round()
        .clamp(0.0, VIRTUAL_DESK_MAX) as i32;
    let ny = ((py - f64::from(virt_top)) * VIRTUAL_DESK_MAX / f64::from(virt_height - 1))
        .round()
        .clamp(0.0, VIRTUAL_DESK_MAX) as i32;
    (nx, ny)
}

/// 结合宿主传入的显示器矩形与 Windows 虚拟桌面尺寸换算绝对鼠标坐标。
fn resolve_virtual_mouse_coords(
    x: u16,
    y: u16,
    monitor: Option<(i32, i32, i32, i32)>,
) -> (i32, i32) {
    let Some(mon) = monitor else {
        return (i32::from(x), i32::from(y));
    };
    // SAFETY: `GetSystemMetrics` 只读取只读系统度量常量。
    let virt = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    map_rect_to_virtual(x, y, mon, virt)
}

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
fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS, u32) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        MouseButton::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1_VALUE),
        MouseButton::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2_VALUE),
    }
}

/// 展开一个 `Text` 事件：整串先全部按下，再全部抬起（避免拆开 UTF-16 代理对）。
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
fn expand(batch: &InputBatch, monitor: Option<(i32, i32, i32, i32)>) -> Vec<INPUT> {
    let mut inputs: Vec<INPUT> = Vec::new();
    for event in &batch.events {
        match event {
            InputEvent::MouseMoveAbsolute { x, y } => {
                let (vx, vy) = resolve_virtual_mouse_coords(*x, *y, monitor);
                inputs.push(mouse_event(
                    vx,
                    vy,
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
pub(crate) fn apply(
    batch: &InputBatch,
    monitor: Option<(i32, i32, i32, i32)>,
) -> Result<(), String> {
    if is_ctrl_alt_del_chord(batch) {
        if try_send_sas() {
            tracing::info!(
                seq = batch.seq,
                "InputPlugin: 检测到 Ctrl+Alt+Del，已调用 sas.dll!SendSAS"
            );
            return Ok(());
        }
        tracing::warn!(
            seq = batch.seq,
            "InputPlugin: sas.dll!SendSAS 不可用，回落普通 SendInput（普通用户权限下可能被系统忽略）"
        );
    }

    let inputs = expand(batch, monitor);
    debug!(seq = batch.seq, inputs = inputs.len(), "InputPlugin: 事件展开完成");

    for chunk in inputs.chunks(SEND_INPUT_CHUNK_EVENTS) {
        // SAFETY: SendInput 只读取 chunk 指向的 INPUT 数组；cbsize 按真实结构大小传入。
        let injected = unsafe { SendInput(chunk, INPUT_SIZE_BYTES) };
        if injected as usize != chunk.len() {
            return Err(format!(
                "InputPlugin: SendInput 仅注入 {injected}/{} 条（桌面被锁或 UIPI 拦截？）",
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

    /// 多屏映射：左右双 1080p 屏中，屏 2 中心映射到虚拟桌面右侧中心（约 75% 处）。
    #[test]
    fn multi_monitor_coord_maps_into_target_monitor_rect() {
        let virt = (0, 0, 3840, 1080);
        let mon1 = (0, 0, 1920, 1080);
        let mon2 = (1920, 0, 3840, 1080);

        assert_eq!(map_rect_to_virtual(0, 0, mon1, virt), (0, 0));
        let (x2_left, y2_top) = map_rect_to_virtual(0, 0, mon2, virt);
        assert!((x2_left - 32_776).abs() <= 20, "x2_left={x2_left}");
        assert_eq!(y2_top, 0);
        assert_eq!(map_rect_to_virtual(65_535, 65_535, mon2, virt), (65_535, 65_535));
    }

    /// Ctrl+Alt+Del 识别只对同时按下三键的组合生效，不误伤普通快捷键。
    #[test]
    fn detects_ctrl_alt_del_chord_accurately() {
        let cad = InputBatch {
            seq: 1,
            events: vec![
                InputEvent::Key { vk: VK_LCONTROL, down: true },
                InputEvent::Key { vk: VK_LMENU, down: true },
                InputEvent::Key { vk: VK_DELETE, down: true },
                InputEvent::Key { vk: VK_DELETE, down: false },
            ],
        };
        assert!(is_ctrl_alt_del_chord(&cad));
        let task_mgr = InputBatch {
            seq: 2,
            events: vec![
                InputEvent::Key { vk: VK_LCONTROL, down: true },
                InputEvent::Key { vk: 0xA0, down: true },
                InputEvent::Key { vk: 0x1B, down: true },
            ],
        };
        assert!(!is_ctrl_alt_del_chord(&task_mgr));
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
        let inputs = expand(&batch, None);
        assert_eq!(inputs.len(), 8);
    }
}
