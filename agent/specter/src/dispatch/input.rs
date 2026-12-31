//! 2600 输入注入 handler：把协议批次翻译成 Windows `SendInput` 调用。
//!
//! 线上格式见 `common/src/input/codec.rs`：`[seq: u32][count: u8][事件...]`，
//! 全部大端。坐标是 0..65535 的归一化值，正好对应
//! `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` 的原生取值范围。
//!
//! 成功不回包：输入事件按 8～16 ms 合批下发，最高约 62.5 批/秒，
//! 每批都回执会把控制通道刷满。只有解码失败或 `SendInput` 注入条数
//! 不符才走错误回执，让操作员立刻看到原因。

use std::sync::Mutex;

use tracing::{debug, warn};

use super::DispatchResult;
use super::error_output_response;

/// 当前正在推流的显示器桌面矩形 `(left, top, right, bottom)`。
///
/// 多显示器场景下，画布传来的 `0..=65535` 坐标相对于当前被采集的那块屏幕；
/// 注入 `SendInput(MOUSEEVENTF_VIRTUALDESK)` 前按该矩形换算到整块虚拟桌面坐标，
/// 避免双屏时点击全部偏移到两块屏拼接后的错误位置。
static ACTIVE_MONITOR_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);

/// 更新当前屏幕流对应的显示器矩形（停流或切回单屏未知区域时传 `None`）。
pub(crate) fn set_active_monitor_rect(rect: Option<(i32, i32, i32, i32)>) {
    let mut slot = ACTIVE_MONITOR_RECT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = rect;
}

/// 读取当前屏幕流对应的显示器矩形。
#[cfg(windows)]
fn active_monitor_rect() -> Option<(i32, i32, i32, i32)> {
    *ACTIVE_MONITOR_RECT.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 单次 `SendInput` 提交的 `INPUT` 条数上限。
///
/// Win32 文档没有给出明确的条数上限，只说输入被 UIPI 拦截或目标桌面不可用时
/// 返回 0；实践中超大数组容易被部分丢弃。按 64 条分片提交既能保住批内顺序，
/// 又给系统留出处理余量。
const SEND_INPUT_CHUNK_EVENTS: usize = 64;

// ─── COMMAND_INPUT (2600) ────────────────────────────────────────────────────

/// 2600 输入 BOF 的 COFF 目标文件，编译自 `bofs/input/input.c`。
///
/// 只在 Windows 上参与编译：非 Windows 构建没有 BOF 加载器，这份数据也没用。
#[cfg(windows)]
const INPUT_BOF_PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/input.o.obf"));
/// 打包态目标文件；首次使用时解包并缓存，产物里不出现 COFF 明文。
#[cfg(windows)]
static INPUT_BOF_OBJECT: std::sync::LazyLock<Vec<u8>> =
    std::sync::LazyLock::new(|| crate::bof_blob::unpack(INPUT_BOF_PACKED));

/// 处理一条 `CommandInput` 任务：解码批次并注入到当前桌面。
///
/// 优先走 BOF（`bofs/input/input.c`）：把「协议字节 → SendInput 事件」的
/// 展开逻辑放进可替换的 `.o`，改注入策略不用重编 agent。加载器不可用
/// （COULD_NOT_RUN / 符号缺失 / 异常）时回落下面的原生实现，行为不变。
pub(super) fn handle_input(payload: &[u8]) -> DispatchResult {
    let batch = match red_cell_common::input::decode(payload) {
        Ok(batch) => batch,
        Err(error) => {
            warn!(%error, "CommandInput: 批次解码失败");
            return error_output_response(&format!("CommandInput: {error}"));
        }
    };

    debug!(seq = batch.seq, events = batch.events.len(), "CommandInput: 收到输入批次");

    #[cfg(windows)]
    {
        match run_input_bof(payload) {
            Ok(()) => DispatchResult::Ignore,
            Err(message) => {
                warn!(seq = batch.seq, %message, "CommandInput: 内联注入失败");
                error_output_response(&message)
            }
        }
    }

    #[cfg(not(windows))]
    {
        match imp::apply(&batch) {
            Ok(()) => DispatchResult::Ignore,
            Err(message) => {
                warn!(seq = batch.seq, %message, "CommandInput: 注入失败");
                error_output_response(&message)
            }
        }
    }
}

/// 屏幕 UDP/KCP 实时输入通道专用直通入口：跳过 BOF 加载开销，直接调用原生 `SendInput`。
///
/// 在 125 Hz 鼠标移动和键盘敲击下，每次事件都重新加载 COFF BOF 会平白增加延迟；
/// 直接解码并调用原生 `imp::apply` 可将单批处理时间控制在 0.1 ms 以内。
pub(crate) fn apply_raw_input_batch(payload: &[u8]) {
    let batch = match red_cell_common::input::decode(payload) {
        Ok(batch) => batch,
        Err(error) => {
            warn!(%error, "KCP 实时 2600 输入批次解码失败");
            return;
        }
    };
    if let Err(message) = imp::apply(&batch) {
        warn!(seq = batch.seq, %message, "KCP 实时 2600 输入注入失败");
    }
}

/// 用 BOF 执行一次输入注入。
///
/// `Ok(())` 是成功且静默；`Err` 是加载器/符号/异常失败或 BOF 自己报出的
/// 参数错误、SendInput 注入条数不符。失败不再回落原生实现。
#[cfg(windows)]
fn run_input_bof(payload: &[u8]) -> Result<(), String> {
    use crate::coffeeldr::{
        BOF_CALLBACK_OUTPUT, BOF_COULD_NOT_RUN, BOF_EXCEPTION, BOF_RAN_OK, BOF_SYMBOL_NOT_FOUND,
        coffee_execute,
    };

    let result = coffee_execute("go", &INPUT_BOF_OBJECT, payload, false);
    let mut ran_ok = false;
    let mut message: Option<String> = None;

    for callback in &result.callbacks {
        match callback.callback_type {
            // 约定：成功时 BOF 一个字都不输出；出现 OUTPUT 就是错误文本。
            // payload 前 4 字节是小端长度，后面是 UTF-8 正文。
            BOF_CALLBACK_OUTPUT => {
                if callback.payload.len() >= 4 {
                    let len = u32::from_le_bytes([
                        callback.payload[0],
                        callback.payload[1],
                        callback.payload[2],
                        callback.payload[3],
                    ]) as usize;
                    let body = &callback.payload[4..];
                    let take = len.min(body.len());
                    if message.is_none() {
                        message = Some(String::from_utf8_lossy(&body[..take]).into_owned());
                    }
                }
            }
            BOF_RAN_OK => ran_ok = true,
            BOF_COULD_NOT_RUN => {
                return Err("内联执行不可用（加载器或符号解析失败）".to_owned());
            }
            BOF_SYMBOL_NOT_FOUND => {
                return Err("内联执行符号解析失败".to_owned());
            }
            BOF_EXCEPTION => {
                return Err("内联执行异常".to_owned());
            }
            other => debug!(callback_type = other, "CommandInput: 忽略未知 BOF 回调"),
        }
    }

    if let Some(text) = message {
        return Err(text);
    }
    if ran_ok {
        return Ok(());
    }
    // 既没有完成标记也没有错误文本：加载器行为异常，直接判失败。
    Err("内联执行未返回完成标记".to_owned())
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
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    use super::{SEND_INPUT_CHUNK_EVENTS, active_monitor_rect};

    /// Windows `MOUSEEVENTF_ABSOLUTE` 坐标最大值（0..=65535）。
    const VIRTUAL_DESK_MAX: f64 = 65_535.0;

    /// Windows 虚拟键码常量：Ctrl / Alt / Delete，用于识别 Ctrl+Alt+Del 组合键。
    const VK_CONTROL: u16 = 0x11;
    const VK_LCONTROL: u16 = 0xA2;
    const VK_RCONTROL: u16 = 0xA3;
    const VK_MENU: u16 = 0x12;
    const VK_LMENU: u16 = 0xA4;
    const VK_RMENU: u16 = 0xA5;
    const VK_DELETE: u16 = 0x2E;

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
    ///
    /// Windows 安全机制禁止用户态 `SendInput` 触发锁屏/UAC 界面的 Ctrl+Alt+Del；
    /// 当 agent 运行在 SYSTEM/服务权限且策略允许模拟 SAS 时，调用 `SendSAS` 可真正唤起安全桌面。
    fn try_send_sas() -> bool {
        // windows-sys 0.59 把 `FreeLibrary` 归在 Foundation 模块下，不在 LibraryLoader 里。
        use windows_sys::Win32::Foundation::FreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
        type SendSasFn = unsafe extern "system" fn(i32);

        // SAFETY: `sas.dll` 与 `SendSAS` 均为合法以 NUL 结尾的静态 ASCII 字符串；
        // 成功加载后在函数返回前配对调用 `FreeLibrary` 释放句柄。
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

    /// 将当前显示器画布内的归一化坐标 `(x, y)` 换算到整块虚拟桌面的 `0..=65535` 坐标。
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
        let py =
            f64::from(mon_top) + (f64::from(y) / VIRTUAL_DESK_MAX) * f64::from((mon_h - 1).max(0));
        let nx = ((px - f64::from(virt_left)) * VIRTUAL_DESK_MAX / f64::from(virt_width - 1))
            .round()
            .clamp(0.0, VIRTUAL_DESK_MAX) as i32;
        let ny = ((py - f64::from(virt_top)) * VIRTUAL_DESK_MAX / f64::from(virt_height - 1))
            .round()
            .clamp(0.0, VIRTUAL_DESK_MAX) as i32;
        (nx, ny)
    }

    /// 结合当前活动显示器矩形与 Windows 虚拟桌面尺寸换算绝对鼠标坐标。
    fn resolve_virtual_mouse_coords(x: u16, y: u16) -> (i32, i32) {
        let Some(mon) = active_monitor_rect() else {
            return (i32::from(x), i32::from(y));
        };
        // SAFETY: `GetSystemMetrics` 只读取只读系统度量常量，无指针参数。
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
                    // 多屏场景下把当前被采显示器的归一化坐标映射到整块虚拟桌面范围，
                    // 单屏时两者重合，结果与原始 `(x, y)` 一致。
                    let (vx, vy) = resolve_virtual_mouse_coords(*x, *y);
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
        if is_ctrl_alt_del_chord(batch) {
            if try_send_sas() {
                tracing::info!(
                    seq = batch.seq,
                    "CommandInput: 检测到 Ctrl+Alt+Del，已调用 sas.dll!SendSAS"
                );
                return Ok(());
            }
            tracing::warn!(
                seq = batch.seq,
                "CommandInput: sas.dll!SendSAS 不可用，回落普通 SendInput（普通用户权限下可能被系统忽略）"
            );
        }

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

        /// 多屏映射：左右双 1080p 屏中，屏 2 中心映射到虚拟桌面右侧中心（约 75% 处）。
        #[test]
        fn multi_monitor_coord_maps_into_target_monitor_rect() {
            let virt = (0, 0, 3840, 1080);
            let mon1 = (0, 0, 1920, 1080);
            let mon2 = (1920, 0, 3840, 1080);

            let (x1_left, y1_top) = map_rect_to_virtual(0, 0, mon1, virt);
            assert_eq!((x1_left, y1_top), (0, 0));

            let (x2_left, y2_top) = map_rect_to_virtual(0, 0, mon2, virt);
            assert!((x2_left - 32_776).abs() <= 20, "x2_left={x2_left}");
            assert_eq!(y2_top, 0);

            let (x2_right, y2_bottom) = map_rect_to_virtual(65_535, 65_535, mon2, virt);
            assert_eq!((x2_right, y2_bottom), (65_535, 65_535));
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

// ─── BOF 结构测试 ────────────────────────────────────────────────────────────

#[cfg(all(test, windows))]
mod bof_tests {
    use super::{INPUT_BOF_OBJECT, run_input_bof};

    /// COFF 头：机种必须是 x86-64（0x8664），节数不能为 0。
    ///
    /// 编译脚本回退到 MSVC 时仍然产出 COFF；这条测试防的是误提交
    /// ELF / PE 可执行文件或空文件。
    #[test]
    fn input_bof_is_x64_coff() {
        assert!(INPUT_BOF_OBJECT.len() > 20, "BOF 目标文件过短");
        let machine = u16::from_le_bytes([INPUT_BOF_OBJECT[0], INPUT_BOF_OBJECT[1]]);
        let sections = u16::from_le_bytes([INPUT_BOF_OBJECT[2], INPUT_BOF_OBJECT[3]]);
        assert_eq!(machine, 0x8664, "BOF 必须是 x86-64 COFF，请用 build-bof.ps1 重新生成");
        assert!(sections > 0, "BOF 至少要有一个节");
    }

    /// 单次 BOF 装载 + 参数校验的耗时基准（默认忽略，需要手动开启）。
    ///
    /// 用 count = 0 的非法批次，参数校验阶段就返回，不会真的调用 SendInput。
    #[test]
    #[ignore = "性能基准，手动运行：cargo test -p specter --lib input_bof_load_bench -- --ignored --test-threads=1"]
    fn input_bof_load_bench() {
        use std::time::Instant;

        let payload = [0u8, 0, 0, 0, 0];
        let start = Instant::now();
        for _ in 0..500 {
            let _ = run_input_bof(&payload);
        }
        let per_call = start.elapsed() / 500;
        println!("input BOF 单次装载约 {per_call:?}");
        assert!(per_call.as_millis() < 50, "单次装载超过 50ms，应该给加载器加镜像缓存");
    }
}
