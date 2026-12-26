//! RDP 键鼠输入编码器（M5 前置）。
//!
//! 两个入口共用同一个 [`RdpInputEncoder`]：
//! - [`RemoteInput`]：进程内归一化事件，Tauri 命令与 AI 工具都往这里发，各自不再拼 RDP PDU；
//! - [`RdpInputEvent`]：前端 `master/src/lib/remoteApi.ts` 的 wire 形状，serde 按 `kind` 标签解析。
//!
//! 两者最后都落到 `ironrdp_input::Database::apply`。按键按下状态、鼠标位置去重、
//! 滚轮 9 位补码夹取都由它负责；本模块只做「业务事件 → ironrdp Operation」的翻译，
//! 不复制这些规则，避免两套状态机打架。

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::Mutex;

use ironrdp_input::{Database, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp_pdu::input::fast_path::FastPathInputEvent;

use super::REMOTE_LOG_TARGET;

/// 复用 ironrdp 的鼠标键枚举，上层不必再包一层无意义的转换。
pub use ironrdp_input::MouseButton;

/// 一格滚轮的刻度（Windows `WHEEL_DELTA`；MS-RDPBCGR 2.2.8.1.5 同值）。
/// 前端一格的 `WheelEvent.deltaY` 通常是 ±100/±120，调用方按需折算后再进来。
pub const WHEEL_DELTA: i16 = 120;

/// Set 1 扫描码的抬起标志：break code 的最高位。
const SCANCODE_BREAK_FLAG: u8 = 0x80;

/// 从 break code 还原 make code 的掩码。
const SCANCODE_MAKE_MASK: u8 = 0x7F;

/// ironrdp-input 的鼠标键位数量（Left / Middle / Right / X1 / X2）。
/// 批内按下状态按 `MouseButton::as_idx()` 索引，长度必须覆盖全部枚举值。
const MOUSE_BUTTON_SLOTS: usize = 5;

/// 左 Shift 的 Set 1 扫描码；跳过未知键的告警要报告当前按住了哪些修饰键。
const SCANCODE_SHIFT_LEFT: u8 = 0x2A;

/// 右 Shift 的 Set 1 扫描码。
const SCANCODE_SHIFT_RIGHT: u8 = 0x36;

/// Ctrl 的 Set 1 扫描码；左右共用这个 make code，右侧靠扩展位区分。
const SCANCODE_CONTROL: u8 = 0x1D;

/// Alt 的 Set 1 扫描码；左右共用这个 make code，右侧靠扩展位区分。
const SCANCODE_ALT: u8 = 0x38;

/// 左 Meta（Win 键）的 Set 1 扫描码；Meta 键一律带扩展位。
const SCANCODE_META_LEFT: u8 = 0x5B;

/// 右 Meta（Win 键）的 Set 1 扫描码；Meta 键一律带扩展位。
const SCANCODE_META_RIGHT: u8 = 0x5C;

/// 坐标越界告警只打一次，避免画布拖拽时刷屏。
static COORD_CLAMP_WARNED: AtomicBool = AtomicBool::new(false);

/// 输入来源：只用于日志 / 审计标签，不改变编码结果。
///
/// 项目已决定不做强制确认与接管锁，人类与 AI 走同一条编码路径；
/// 这个字段只用来回答「这条输入是谁发的」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSource {
    /// 人类用户（画布上的真实鼠标键盘）。
    Human,
    /// AI 工具或代理循环（模型调用的输入工具）。
    Ai,
}

/// 归一化输入事件：上层（Tauri 命令 / AI 工具）都往这里发，不各自拼 RDP PDU。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteInput {
    /// 鼠标移动到远端桌面上的像素坐标。
    ///
    /// 单位是「远端桌面像素」，不是 CSS 像素，也不是已经归一化的 0..=65535。
    /// ironrdp 的 MousePdu 直接把像素写进 xPos/yPos（无 WMODE、无缩放），
    /// 所以这里原样上传，只按 [`RdpInputEncoder::set_viewport`] 给的桌面尺寸夹取越界值。
    MouseMove { x: u16, y: u16 },
    /// 鼠标键按下 / 抬起。落点即当前鼠标位置，需要换位时先发 [`RemoteInput::MouseMove`]。
    MouseButton {
        /// 左右中三键之一。
        button: MouseButton,
        /// true = 按下，false = 抬起。
        pressed: bool,
    },
    /// 滚轮。正值 = 向前滚（远离用户，等同 Windows 正向 `WHEEL_DELTA`），一格 = 120。
    ///
    /// 向上取整到整数格后直接交给 ironrdp：wire 上的 9 位补码与负数符号位由它处理。
    Wheel {
        /// 滚轮刻度，i16；一格 = [`WHEEL_DELTA`]。
        delta: i16,
    },
    /// 物理按键。入参是 make code；若调用方给的是 break code（>= 0x80）会被归一化为抬起。
    Key {
        /// Set 1 扫描码 make code（0x00–0x7F）。
        scancode: u8,
        /// 是否为扩展键（方向键、右 Ctrl/Alt、Win 键等）。
        extended: bool,
        /// true = 按下，false = 抬起。
        pressed: bool,
    },
}

/// 前端 wire 上的鼠标键：只开放左/右/中，X1/X2 暂不进契约。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RdpMouseButton {
    /// 左键。
    Left,
    /// 右键。
    Right,
    /// 中键（滚轮按下）。
    Middle,
}

impl From<RdpMouseButton> for MouseButton {
    fn from(button: RdpMouseButton) -> Self {
        match button {
            RdpMouseButton::Left => MouseButton::Left,
            RdpMouseButton::Right => MouseButton::Right,
            RdpMouseButton::Middle => MouseButton::Middle,
        }
    }
}

/// 前端发来的 RDP 输入事件（`master/src/lib/remoteApi.ts` 是唯一真源）。
///
/// serde 形状固定为 `{"kind": ...}` 的 internally-tagged 枚举，字段名 camelCase：
/// 变体名由 `rename_all` 改名，结构体变体里的字段由 `rename_all_fields` 改名
/// （只写 `rename_all` 不会改字段名，`delta_y` 会变成 `delta_y` 而不是 `deltaY`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RdpInputEvent {
    /// 鼠标移动；x/y 是远端桌面像素坐标，越界按远端桌面尺寸夹取。
    MouseMove {
        /// 远端桌面像素横坐标。
        #[serde(deserialize_with = "deserialize_coord")]
        x: u16,
        /// 远端桌面像素纵坐标。
        #[serde(deserialize_with = "deserialize_coord")]
        y: u16,
    },
    /// 鼠标键事件；x/y 与 [`RdpInputEvent::MouseMove`] 同义，先移动再按键。
    MouseButton {
        /// 左/右/中键。
        button: RdpMouseButton,
        /// true = 按下，false = 抬起。
        pressed: bool,
        /// 远端桌面像素横坐标。
        #[serde(deserialize_with = "deserialize_coord")]
        x: u16,
        /// 远端桌面像素纵坐标。
        #[serde(deserialize_with = "deserialize_coord")]
        y: u16,
    },
    /// 滚轮；`deltaY` 是浏览器 `WheelEvent.deltaY` 原值（正值 = 向下滚）。
    ///
    /// RDP 的约定正好相反（正值 = 远离用户 / 向上），编码时取负号，
    /// 前端直接透传 `WheelEvent.deltaY` 即可。
    Wheel {
        /// 远端桌面像素横坐标。
        #[serde(deserialize_with = "deserialize_coord")]
        x: u16,
        /// 远端桌面像素纵坐标。
        #[serde(deserialize_with = "deserialize_coord")]
        y: u16,
        /// 浏览器 `WheelEvent.deltaY` 原值，i16；一格通常是 120。
        /// 精密触控板与缩放 WebView 可能产生浮点小数，反序列化时四舍五入并夹取到 i16。
        #[serde(deserialize_with = "deserialize_wheel_delta")]
        delta_y: i16,
    },
    /// 物理按键；`code` 是 DOM `KeyboardEvent.code` 原值（如 `KeyA` / `ArrowLeft`）。
    Key {
        /// `KeyboardEvent.code` 原值，只接受白名单内的按键。
        code: String,
        /// true = 按下，false = 抬起。
        pressed: bool,
    },
    /// 已组合好的可打印文本（中文输入法等 IME 提交结果）。
    ///
    /// 不走扫描码，直接用 RDP 的 Unicode 键盘事件：每个字符先按下再抬起，
    /// 这样中文、emoji 都不依赖远端键盘布局。
    Text {
        /// 已组合好的文本；按 Unicode 码点逐字符发送。
        text: String,
    },
}

/// 把 JSON 里的数字夹到 u16 坐标域：允许小数（画布换算可能带小数），四舍五入后夹取。
fn deserialize_coord<'de, D>(deserializer: D) -> Result<u16, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = f64::deserialize(deserializer)?;
    Ok(clamp_coord(raw))
}

/// 把 JSON 里的滚轮增量夹到 i16：精密触控板与缩放 WebView 常产小数 `deltaY`，
/// 允许按浮点读取并四舍五入钳位，避免整批 `remote_rdp_input` 反序列化失败。
fn deserialize_wheel_delta<'de, D>(deserializer: D) -> Result<i16, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = f64::deserialize(deserializer)?;
    Ok(clamp_wheel_delta(raw))
}

/// 四舍五入 + 夹取到 `i16::MIN..=i16::MAX`；NaN / 无穷按 0 处理。
fn clamp_wheel_delta(raw: f64) -> i16 {
    if !raw.is_finite() {
        return 0;
    }
    raw.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// 四舍五入 + 夹取到 0..=65535；NaN / 无穷按 0 处理。
fn clamp_coord(raw: f64) -> u16 {
    let rounded = if raw.is_finite() { raw.round() } else { 0.0 };
    let clamped = rounded.clamp(0.0, f64::from(u16::MAX));
    if clamped != rounded && !COORD_CLAMP_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            target: REMOTE_LOG_TARGET,
            raw,
            "RDP 输入坐标超出 u16 范围，已夹到 0..=65535（本条只在首次出现时告警）"
        );
    }
    // clamp 之后一定落在 0..=65535，as 转换是饱和的，不会回绕。
    clamped as u16
}

/// RDP 输入编码器：内部包一个 ironrdp 状态库，外加视口尺寸用于像素 → 绝对坐标换算。
pub struct RdpInputEncoder {
    /// ironrdp 的按键 / 鼠标状态机；去重、自动重复与滚轮夹取都在里面。
    database: Database,
    /// 远端桌面像素尺寸；只用于把像素坐标夹进桌面范围，None 表示不做越界夹取。
    viewport: Option<(u16, u16)>,
    /// 「未设视口」告警只打一次，避免每个 mouseMove 都刷日志。
    warned_missing_viewport: bool,
}

impl fmt::Debug for RdpInputEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RdpInputEncoder")
            .field("viewport", &self.viewport)
            .field("mouse_position", &self.database.mouse_position())
            .finish()
    }
}

impl Default for RdpInputEncoder {
    fn default() -> Self {
        Self { database: Database::new(), viewport: None, warned_missing_viewport: false }
    }
}

impl RdpInputEncoder {
    /// 新建编码器：鼠标位置从 (0,0) 起步，与 RDP 会话初始状态一致。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置远端桌面像素尺寸，只用来把越界像素夹进桌面范围。
    ///
    /// 出处：ironrdp-pdu 的 MousePdu 把 xPos/yPos 原样写入 16 位字段，
    /// 没有 WMODE 也没有归一化换算；坐标语义就是桌面像素，因此不乘 65535。
    pub fn set_viewport(&mut self, width: u16, height: u16) {
        self.viewport = Some((width, height));
    }

    /// 编码一条归一化事件，返回 0–2 条 FastPath 输入事件。
    ///
    /// 返回空表示该事件不改变远端状态（例如鼠标坐标没变、重复按下同一键），
    /// 这是 ironrdp 状态机的正常去重行为，不是错误。
    /// 若该鼠标键仍处于按下状态，就先追加一条抬起。
    ///
    /// `ironrdp_input::Database::apply` 对「已经按下」的 `MouseButtonPressed` 会静默忽略
    /// （`was_pressed == true` 时不产出任何 PDU）。只要有一次抬起没送达——切标签被门禁
    /// 丢掉、指针移出画布取不到坐标、窗口失焦——远端就永久停在按下态，之后每一次点击
    /// 都被去重成 0 条事件：画面还在动，左键右键却全无反应。
    ///
    /// 这里在每次按下前自愈：多出的那条抬起对远端只是一次无害的松手；
    /// 正常点击（数据库里该键本来没按下）不会产生任何多余事件。
    fn heal_stuck_press(&self, button: MouseButton, operations: &mut Vec<Operation>) {
        if !self.database.is_mouse_button_pressed(button) {
            return;
        }
        operations.push(Operation::MouseButtonReleased(button));
        tracing::warn!(
            target: REMOTE_LOG_TARGET,
            ?button,
            "检测到鼠标键残留按下，已自动补发抬起"
        );
    }

    pub fn encode(&mut self, event: RemoteInput) -> Vec<FastPathInputEvent> {
        let mut operations = Vec::new();
        match event {
            RemoteInput::MouseMove { x, y } => {
                operations.push(Operation::MouseMove(self.absolute_position(x, y)));
            }
            RemoteInput::MouseButton { button, pressed } => {
                if pressed {
                    self.heal_stuck_press(button, &mut operations);
                    operations.push(Operation::MouseButtonPressed(button));
                } else {
                    operations.push(Operation::MouseButtonReleased(button));
                }
            }
            RemoteInput::Wheel { delta } => {
                operations.push(Operation::WheelRotations(WheelRotations {
                    is_vertical: true,
                    rotation_units: delta,
                }))
            }
            RemoteInput::Key { scancode, extended, pressed } => {
                let (make_code, pressed) = normalize_scancode(scancode, pressed);
                let scancode = Scancode::from_u8(extended, make_code);
                if pressed {
                    operations.push(Operation::KeyPressed(scancode));
                } else {
                    operations.push(Operation::KeyReleased(scancode));
                }
            }
        }

        self.database.apply(operations).into_vec()
    }

    /// 编码一批前端事件；逐事件跳过不认识的键盘 code，不再整批拒绝。
    ///
    /// 先移动再按键：wire 上鼠标键 / 滚轮事件不带坐标，必须先把指针挪到位，
    /// 否则点在旧位置。坐标没变时 ironrdp 会自动省掉那次 move。
    ///
    /// 跳过策略：一个未知 code 只丢它自己，打一条 `warn!`（带 code 与当前修饰键），
    /// 同批的鼠标移动、后续按键照常编码。旧实现整批返回 `Err`，用户在打字的
    /// 同一批里夹一个分号就会连带丢掉鼠标移动，表现成「键盘卡死」。
    ///
    /// 返回值：只要本批有至少一个事件被接受就返回 `Ok`——哪怕 ironrdp 状态机
    /// 把重复按下 / 原地移动全部去重成 0 条 PDU，那也是正常结果。只有「整批每一个
    /// 事件都是未知 code」才返回 `Err`：这种批次没有任何可应用的输入，保留错误
    /// 路径能让前端发现契约外的 code，同时不影响混杂批次（那才是卡死的根因）。
    pub fn encode_events(
        &mut self,
        events: &[RdpInputEvent],
    ) -> Result<Vec<FastPathInputEvent>, String> {
        let mut operations = Vec::new();
        // 已接受的事件数（不论 ironrdp 是否去重），用来判断「整批全军覆没」。
        let mut accepted_count: usize = 0;
        // 被跳过的未知 code，按出现顺序保留；只用于生成整批失败时的错误串。
        let mut skipped_codes: Vec<&str> = Vec::new();
        // 修饰键状态 = 已落地状态 + 本批已处理事件；告警要能回答「按着谁在打这个键」。
        let mut modifiers = ModifierState::from_database(&self.database);
        // 本批内各鼠标键的虚拟按下状态：`apply` 要等整批结束才执行，
        // 中途只查 `Database` 会把同批里的「先抬起再按下」误判成仍然按下。
        let mut batch_pressed: [Option<bool>; MOUSE_BUTTON_SLOTS] = [None; MOUSE_BUTTON_SLOTS];

        for event in events {
            match event {
                RdpInputEvent::MouseMove { x, y } => {
                    operations.push(Operation::MouseMove(self.absolute_position(*x, *y)));
                    accepted_count += 1;
                }
                RdpInputEvent::MouseButton { button, pressed, x, y } => {
                    operations.push(Operation::MouseMove(self.absolute_position(*x, *y)));
                    let button = MouseButton::from(*button);
                    let slot = button.as_idx();
                    let effective = batch_pressed[slot]
                        .unwrap_or_else(|| self.database.is_mouse_button_pressed(button));
                    if *pressed && effective {
                        // 上一次抬起丢了：先补一条抬起，否则这条按下会被去重吞掉。
                        operations.push(Operation::MouseButtonReleased(button));
                        tracing::warn!(
                            target: REMOTE_LOG_TARGET,
                            ?button,
                            "检测到鼠标键残留按下，已自动补发抬起"
                        );
                    }
                    batch_pressed[slot] = Some(*pressed);
                    operations.push(if *pressed {
                        Operation::MouseButtonPressed(button)
                    } else {
                        Operation::MouseButtonReleased(button)
                    });
                    accepted_count += 1;
                }
                RdpInputEvent::Wheel { x, y, delta_y } => {
                    operations.push(Operation::MouseMove(self.absolute_position(*x, *y)));
                    operations.push(Operation::WheelRotations(WheelRotations {
                        is_vertical: true,
                        // DOM 的 deltaY 正值向下；RDP 正值远离用户（向上），所以取负。
                        rotation_units: delta_y.saturating_neg(),
                    }));
                    accepted_count += 1;
                }
                RdpInputEvent::Key { code, pressed } => {
                    let Some((make_code, extended)) = dom_code_to_scancode(code) else {
                        // 未知 code 只丢这一条；同批其余事件继续，避免一个键废掉整批。
                        let modifiers_label = modifiers.label();
                        tracing::warn!(
                            target: REMOTE_LOG_TARGET,
                            code = %code,
                            pressed = *pressed,
                            modifiers = %modifiers_label,
                            "RDP 输入跳过未知键盘 code「{code}」（当前修饰键：{modifiers_label}）；同批其余事件继续编码"
                        );
                        skipped_codes.push(code.as_str());
                        continue;
                    };
                    // 先把本批里的修饰键变化记下来，后面若遇到未知 code 才能报准。
                    modifiers.observe(make_code, extended, *pressed);
                    let scancode = Scancode::from_u8(extended, make_code);
                    operations.push(if *pressed {
                        Operation::KeyPressed(scancode)
                    } else {
                        Operation::KeyReleased(scancode)
                    });
                    accepted_count += 1;
                }
                RdpInputEvent::Text { text } => {
                    // Unicode 事件按 UTF-16 码元发送，surrogate pair 由 ironrdp 自己拆。
                    for character in text.chars() {
                        operations.push(Operation::UnicodeKeyPressed(character));
                        operations.push(Operation::UnicodeKeyReleased(character));
                    }
                    accepted_count += 1;
                }
            }
        }

        // 整批都是未知 code：没有任何可应用的输入，保留错误路径（回第一条 code 的可读原因）。
        if accepted_count == 0
            && let Some(first) = skipped_codes.first()
        {
            return Err(unsupported_key_message(first));
        }

        Ok(self.database.apply(operations).into_vec())
    }

    /// 最近的鼠标位置（绝对坐标），供上层做「指针是否在画面内」之类的判断。
    pub fn mouse_position(&self) -> MousePosition {
        self.database.mouse_position()
    }

    /// 像素坐标夹进远端桌面范围后直传；未设视口时不夹取，只告警一次。
    fn absolute_position(&mut self, x: u16, y: u16) -> MousePosition {
        match self.viewport {
            Some((width, height)) => MousePosition {
                x: x.min(width.saturating_sub(1)),
                y: y.min(height.saturating_sub(1)),
            },
            None => {
                if !self.warned_missing_viewport {
                    self.warned_missing_viewport = true;
                    tracing::warn!(
                        target: REMOTE_LOG_TARGET,
                        "未设置 RDP 视口尺寸：鼠标像素直传，不做越界夹取；请先调用 set_viewport(width, height)"
                    );
                }
                MousePosition { x, y }
            }
        }
    }
}

/// break code（>= 0x80）归一化为 make code + 抬起，避免服务端把 0x9E 当成另一个键。
fn normalize_scancode(scancode: u8, pressed: bool) -> (u8, bool) {
    if scancode & SCANCODE_BREAK_FLAG != 0 {
        (scancode & SCANCODE_MAKE_MASK, false)
    } else {
        (scancode, pressed)
    }
}

/// 便捷入口：等价于 [`RdpInputEncoder::encode_events`]，保留 `encode_events(...)` 的调用形状。
///
/// 之所以还要传编码器：鼠标位置与按键状态是跨批次延续的，无状态函数会把
/// 「上一批 move、这一批 click」的落点退回 (0,0)。
pub fn encode_events(
    encoder: &mut RdpInputEncoder,
    events: &[RdpInputEvent],
) -> Result<Vec<FastPathInputEvent>, String> {
    encoder.encode_events(events)
}

/// 不支持按键时的中文错误串；带上原 code 方便前端定位。
///
/// 只在「整批事件都是未知 code」时使用；混杂批次会跳过未知项继续编码。
fn unsupported_key_message(code: &str) -> String {
    format!(
        "不支持的键盘 code「{code}」：仅支持 A-Z、0-9、F1-F12、方向键与 Home/End/PageUp/PageDown/Insert/Delete、符号键（; , . / ' [ ] - = ` \\）、CapsLock/NumLock、小键盘，以及 Space/Tab/Enter/Escape/Backspace 与左右 Shift/Ctrl/Alt/Meta"
    )
}

/// 跳过未知 code 时要报告的修饰键状态。
///
/// 来源有两层：编码器里已落地的状态（上一批按住的键）+ 本批已经处理过的事件。
/// 只看本批会漏掉「上一批按住 Ctrl、这一批按错键」的情况。
#[derive(Debug, Clone, Copy, Default)]
struct ModifierState {
    /// 左/右 Shift 是否按下。
    shift: bool,
    /// 左/右 Ctrl 是否按下。
    ctrl: bool,
    /// 左/右 Alt 是否按下。
    alt: bool,
    /// 左/右 Meta（Win 键）是否按下。
    meta: bool,
}

impl ModifierState {
    /// 从 ironrdp 数据库读出当前按住的修饰键；左右两侧都查，右侧靠扩展位区分。
    fn from_database(database: &Database) -> Self {
        Self {
            shift: database.is_key_pressed(Scancode::from_u8(false, SCANCODE_SHIFT_LEFT))
                || database.is_key_pressed(Scancode::from_u8(false, SCANCODE_SHIFT_RIGHT)),
            ctrl: database.is_key_pressed(Scancode::from_u8(false, SCANCODE_CONTROL))
                || database.is_key_pressed(Scancode::from_u8(true, SCANCODE_CONTROL)),
            alt: database.is_key_pressed(Scancode::from_u8(false, SCANCODE_ALT))
                || database.is_key_pressed(Scancode::from_u8(true, SCANCODE_ALT)),
            meta: database.is_key_pressed(Scancode::from_u8(true, SCANCODE_META_LEFT))
                || database.is_key_pressed(Scancode::from_u8(true, SCANCODE_META_RIGHT)),
        }
    }

    /// 用本批里已经映射成功的按键更新状态；不是修饰键时保持原值。
    fn observe(&mut self, make_code: u8, extended: bool, pressed: bool) {
        match (make_code, extended) {
            (SCANCODE_SHIFT_LEFT | SCANCODE_SHIFT_RIGHT, false) => self.shift = pressed,
            (SCANCODE_CONTROL, _) => self.ctrl = pressed,
            (SCANCODE_ALT, _) => self.alt = pressed,
            (SCANCODE_META_LEFT | SCANCODE_META_RIGHT, true) => self.meta = pressed,
            _ => {}
        }
    }

    /// 生成日志用标签；没有修饰键时返回「无」，避免打印空串。
    fn label(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.meta {
            parts.push("Meta");
        }
        if parts.is_empty() { "无".to_owned() } else { parts.join("+") }
    }
}

/// DOM `KeyboardEvent.code` → Set 1 扫描码（make code + 是否扩展）。
///
/// 表里没有的一律返回 None，由调用方转成明确错误；不做「猜键位」的模糊匹配，
/// 免得中文输入法或自定义键盘悄悄发出错键。
fn dom_code_to_scancode(code: &str) -> Option<(u8, bool)> {
    let mapped = match code {
        // 字母区：QWERTY / ASDF / ZXCV 三行的 Set 1 make code。
        "KeyQ" => (0x10, false),
        "KeyW" => (0x11, false),
        "KeyE" => (0x12, false),
        "KeyR" => (0x13, false),
        "KeyT" => (0x14, false),
        "KeyY" => (0x15, false),
        "KeyU" => (0x16, false),
        "KeyI" => (0x17, false),
        "KeyO" => (0x18, false),
        "KeyP" => (0x19, false),
        "KeyA" => (0x1E, false),
        "KeyS" => (0x1F, false),
        "KeyD" => (0x20, false),
        "KeyF" => (0x21, false),
        "KeyG" => (0x22, false),
        "KeyH" => (0x23, false),
        "KeyJ" => (0x24, false),
        "KeyK" => (0x25, false),
        "KeyL" => (0x26, false),
        "KeyZ" => (0x2C, false),
        "KeyX" => (0x2D, false),
        "KeyC" => (0x2E, false),
        "KeyV" => (0x2F, false),
        "KeyB" => (0x30, false),
        "KeyN" => (0x31, false),
        "KeyM" => (0x32, false),
        // 数字区：1..9 连续，0 紧跟在 9 后面，不能按自然顺序查表。
        "Digit1" => (0x02, false),
        "Digit2" => (0x03, false),
        "Digit3" => (0x04, false),
        "Digit4" => (0x05, false),
        "Digit5" => (0x06, false),
        "Digit6" => (0x07, false),
        "Digit7" => (0x08, false),
        "Digit8" => (0x09, false),
        "Digit9" => (0x0A, false),
        "Digit0" => (0x0B, false),
        // 功能区：F1..F10 连续，F11/F12 跳到 0x57/0x58。
        "F1" => (0x3B, false),
        "F2" => (0x3C, false),
        "F3" => (0x3D, false),
        "F4" => (0x3E, false),
        "F5" => (0x3F, false),
        "F6" => (0x40, false),
        "F7" => (0x41, false),
        "F8" => (0x42, false),
        "F9" => (0x43, false),
        "F10" => (0x44, false),
        "F11" => (0x57, false),
        "F12" => (0x58, false),
        // 基础编辑键。
        "Escape" => (0x01, false),
        "Backspace" => (0x0E, false),
        "Tab" => (0x0F, false),
        "Enter" => (0x1C, false),
        "Space" => (0x39, false),
        // 修饰键：右 Ctrl/Alt 与 Meta 必须置扩展位，否则远端会识别成左键或别的组合。
        "ShiftLeft" => (0x2A, false),
        "ShiftRight" => (0x36, false),
        "ControlLeft" => (0x1D, false),
        "ControlRight" => (0x1D, true),
        "AltLeft" => (0x38, false),
        "AltRight" => (0x38, true),
        "MetaLeft" => (0x5B, true),
        "MetaRight" => (0x5C, true),
        // 方向键与导航键：必须扩展，否则服务端会当成数字小键盘。
        "ArrowUp" => (0x48, true),
        "ArrowDown" => (0x50, true),
        "ArrowLeft" => (0x4B, true),
        "ArrowRight" => (0x4D, true),
        "Home" => (0x47, true),
        "End" => (0x4F, true),
        "PageUp" => (0x49, true),
        "PageDown" => (0x51, true),
        "Insert" => (0x52, true),
        "Delete" => (0x53, true),
        // 符号 / OEM 键：美国布局的 Set 1 扫描码，均为非扩展键。
        "Backquote" => (0x29, false),
        "Minus" => (0x0C, false),
        "Equal" => (0x0D, false),
        "BracketLeft" => (0x1A, false),
        "BracketRight" => (0x1B, false),
        "Backslash" => (0x2B, false),
        "Semicolon" => (0x27, false),
        "Quote" => (0x28, false),
        "Comma" => (0x33, false),
        "Period" => (0x34, false),
        "Slash" => (0x35, false),
        // 锁定键：CapsLock 与 NumLock 都是普通键（非扩展），按下 / 抬起由远端自己翻转状态。
        "CapsLock" => (0x3A, false),
        "NumLock" => (0x45, false),
        // 小键盘数字：与导航键共用扫描码，靠远端 NumLock 状态解释成数字还是导航。
        // 这一组在 Set 1 里绝不能带扩展位，否则会变成 Home / 方向键。
        "Numpad0" => (0x52, false),
        "Numpad1" => (0x4F, false),
        "Numpad2" => (0x50, false),
        "Numpad3" => (0x51, false),
        "Numpad4" => (0x4B, false),
        "Numpad5" => (0x4C, false),
        "Numpad6" => (0x4D, false),
        "Numpad7" => (0x47, false),
        "Numpad8" => (0x48, false),
        "Numpad9" => (0x49, false),
        "NumpadMultiply" => (0x37, false),
        "NumpadAdd" => (0x4E, false),
        "NumpadSubtract" => (0x4A, false),
        "NumpadDecimal" => (0x53, false),
        // 这两个必须扩展：NumpadEnter 不带会被当成主键盘 Enter，
        // NumpadDivide 与主键盘 Slash 共用 0x35，不带扩展位无法区分。
        "NumpadEnter" => (0x1C, true),
        "NumpadDivide" => (0x35, true),
        _ => return None,
    };
    Some(mapped)
}

/// 每会话一把输入锁：人类与 AI 的事件按到达顺序串行写入通道。
///
/// 选型：`tokio::sync::Mutex` 是公平 FIFO，先到先拿；且锁内只做同步编码、
/// 不跨 await，拿到锁到释放之间不会被别的任务插队。
pub struct InputGate {
    /// 编码器连同锁一起持有：状态（鼠标位置、按键位图）必须与串行化边界一致。
    encoder: Mutex<RdpInputEncoder>,
}

impl InputGate {
    /// 新建空闸门；内部编码器从 (0,0) 起步。
    pub fn new() -> Self {
        Self { encoder: Mutex::new(RdpInputEncoder::new()) }
    }

    /// 设置远端桌面像素尺寸（建议会话握手拿到分辨率后立刻调用）。
    pub async fn set_viewport(&self, width: u16, height: u16) {
        let mut encoder = self.encoder.lock().await;
        encoder.set_viewport(width, height);
    }

    /// 提交一条归一化事件；人类与 AI 共用，按到达顺序串行编码。
    pub async fn submit(&self, source: InputSource, event: RemoteInput) -> Vec<FastPathInputEvent> {
        let mut encoder = self.encoder.lock().await;
        let encoded = encoder.encode(event);
        tracing::debug!(
            target: REMOTE_LOG_TARGET,
            ?source,
            ?event,
            pdu_count = encoded.len(),
            "RDP 输入已编码"
        );
        encoded
    }

    /// 提交一批前端事件；不认识的 code 逐条跳过，只有整批都不可用才返回错误。
    pub async fn submit_events(
        &self,
        source: InputSource,
        events: &[RdpInputEvent],
    ) -> Result<Vec<FastPathInputEvent>, String> {
        let mut encoder = self.encoder.lock().await;
        let encoded = encoder.encode_events(events)?;
        tracing::debug!(
            target: REMOTE_LOG_TARGET,
            ?source,
            event_count = events.len(),
            pdu_count = encoded.len(),
            "RDP 输入批次已编码"
        );
        Ok(encoded)
    }

    /// 借用编码器执行一段同步逻辑（批量事务、读鼠标位置、测试钩子）。
    ///
    /// 闭包里不要 await：闸门的意义就是「拿到锁到编完」之间不交出执行权。
    pub async fn with_input<R>(&self, f: impl FnOnce(&mut RdpInputEncoder) -> R) -> R {
        let mut encoder = self.encoder.lock().await;
        f(&mut encoder)
    }
}

impl Default for InputGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Duration;

    use ironrdp_pdu::input::fast_path::KeyboardFlags;
    use ironrdp_pdu::input::mouse::PointerFlags;

    use super::*;

    /// 从事件流里挑出键盘事件，测试断言只看它们。
    fn keyboard_events(events: &[FastPathInputEvent]) -> Vec<(KeyboardFlags, u8)> {
        events
            .iter()
            .filter_map(|event| match event {
                FastPathInputEvent::KeyboardEvent(flags, code) => Some((*flags, *code)),
                _ => None,
            })
            .collect()
    }

    /// 从事件流里挑出第一条普通鼠标事件（不含 MouseX）。
    fn first_mouse(events: &[FastPathInputEvent]) -> &ironrdp_pdu::input::MousePdu {
        match events.first() {
            Some(FastPathInputEvent::MouseEvent(pdu)) => pdu,
            other => panic!("期望 MouseEvent，实际 {other:?}"),
        }
    }

    #[test]
    fn key_press_release_symmetric() {
        let mut encoder = RdpInputEncoder::new();

        let down =
            encoder.encode(RemoteInput::Key { scancode: 0x1E, extended: false, pressed: true });
        let up =
            encoder.encode(RemoteInput::Key { scancode: 0x1E, extended: false, pressed: false });

        let down = keyboard_events(&down);
        let up = keyboard_events(&up);
        assert_eq!(down.len(), 1, "一次按下只应产生一条键盘事件");
        assert_eq!(up.len(), 1, "一次抬起只应产生一条键盘事件");
        assert_eq!(down[0].1, 0x1E);
        assert_eq!(up[0].1, 0x1E);
        assert!(!down[0].0.contains(KeyboardFlags::RELEASE));
        assert!(up[0].0.contains(KeyboardFlags::RELEASE));
    }

    #[test]
    fn key_extended_flag_does_not_set_break_bit() {
        let mut encoder = RdpInputEncoder::new();
        let events =
            encoder.encode(RemoteInput::Key { scancode: 0x4B, extended: true, pressed: true });

        let events = keyboard_events(&events);
        assert_eq!(events.len(), 1);
        assert!(events[0].0.contains(KeyboardFlags::EXTENDED));
        assert_eq!(events[0].1, 0x4B, "扩展键靠 flags 表达，不能把 0x80 写进 code");
    }

    #[test]
    fn wheel_direction_and_clamp() {
        let mut encoder = RdpInputEncoder::new();

        let forward = encoder.encode(RemoteInput::Wheel { delta: WHEEL_DELTA });
        let pdu = first_mouse(&forward);
        assert!(pdu.flags.contains(PointerFlags::VERTICAL_WHEEL));
        assert_eq!(pdu.number_of_wheel_rotation_units, WHEEL_DELTA);

        // wire 只装得下 9 位补码，-1000 必须被 ironrdp 夹到 -256。
        let clamped = encoder.encode(RemoteInput::Wheel { delta: -1000 });
        let pdu = first_mouse(&clamped);
        assert_eq!(pdu.number_of_wheel_rotation_units, -256);
        // 方向位由 ironrdp-pdu 的 Encode 从负值推导（WHEEL_NEGATIVE 只在编码时补），
        // 内存里的 MousePdu.flags 只带 VERTICAL_WHEEL；判断方向要看数值符号。
        assert!(pdu.number_of_wheel_rotation_units.is_negative());
    }

    #[test]
    fn mouse_move_absolute_bounds() {
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(1920, 1080);

        // 初始位置就是 (0,0)，这次移动被去重成 0 条事件，属于预期行为。
        assert!(encoder.encode(RemoteInput::MouseMove { x: 0, y: 0 }).is_empty());

        let edge = encoder.encode(RemoteInput::MouseMove { x: 1919, y: 1079 });
        let pdu = first_mouse(&edge);
        assert_eq!((pdu.x_position, pdu.y_position), (1919, 1079));

        let back = encoder.encode(RemoteInput::MouseMove { x: 0, y: 0 });
        let pdu = first_mouse(&back);
        assert_eq!((pdu.x_position, pdu.y_position), (0, 0));

        // 越界像素夹到桌面右下角，不 panic、不回绕。
        let over = encoder.encode(RemoteInput::MouseMove { x: 5000, y: 5000 });
        let pdu = first_mouse(&over);
        assert_eq!((pdu.x_position, pdu.y_position), (1919, 1079));
    }

    #[test]
    fn mouse_move_without_viewport_passes_through() {
        let mut encoder = RdpInputEncoder::new();
        let events = encoder.encode(RemoteInput::MouseMove { x: 700, y: 500 });
        let pdu = first_mouse(&events);
        assert_eq!((pdu.x_position, pdu.y_position), (700, 500));
    }

    /// 从事件流里挑出鼠标键事件（带左/右/中键位），返回 flags 序列。
    fn button_flags(events: &[FastPathInputEvent]) -> Vec<PointerFlags> {
        events
            .iter()
            .filter_map(|event| match event {
                FastPathInputEvent::MouseEvent(pdu)
                    if pdu.flags.intersects(
                        PointerFlags::LEFT_BUTTON
                            | PointerFlags::RIGHT_BUTTON
                            | PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
                    ) =>
                {
                    Some(pdu.flags)
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn repeated_press_self_heals() {
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(1920, 1080);

        let first =
            encoder.encode(RemoteInput::MouseButton { button: MouseButton::Left, pressed: true });
        let flags = button_flags(&first);
        assert_eq!(flags.len(), 1, "首次按下只产生一条 DOWN");
        assert!(flags[0].contains(PointerFlags::DOWN));

        // 抬起丢失后再次按下：必须先补一条抬起，远端才不会永久卡在按下态。
        let second =
            encoder.encode(RemoteInput::MouseButton { button: MouseButton::Left, pressed: true });
        let flags = button_flags(&second);
        assert_eq!(flags.len(), 2, "检测到残留按下应补发 UP + DOWN");
        assert!(!flags[0].contains(PointerFlags::DOWN), "第一条必须是抬起");
        assert!(flags[1].contains(PointerFlags::DOWN), "第二条才是新的按下");
        assert!(
            encoder.database.is_mouse_button_pressed(MouseButton::Left),
            "自愈后仍应处于按下态"
        );
    }

    #[test]
    fn wire_repeated_press_self_heals() {
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(1920, 1080);
        let press = [RdpInputEvent::MouseButton {
            button: RdpMouseButton::Left,
            pressed: true,
            x: 10,
            y: 10,
        }];

        let first = encoder.encode_events(&press).expect("首次按下应被接受");
        assert_eq!(button_flags(&first).len(), 1, "首次按下只产生一条 DOWN");

        let second = encoder.encode_events(&press).expect("重复按下不应报错");
        let flags = button_flags(&second);
        assert_eq!(flags.len(), 2, "wire 路径同样要先补 UP 再发 DOWN");
        assert!(!flags[0].contains(PointerFlags::DOWN));
        assert!(flags[1].contains(PointerFlags::DOWN));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn gate_serializes_human_and_ai() {
        let gate = Arc::new(InputGate::new());
        let log = Arc::new(StdMutex::new(Vec::<&'static str>::new()));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let gate = Arc::clone(&gate);
            let log = Arc::clone(&log);
            handles.push(tokio::spawn(async move {
                gate.with_input(|_encoder| {
                    {
                        let mut log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        log.push("enter");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    {
                        let mut log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        log.push("exit");
                    }
                })
                .await;
            }));
        }
        for handle in handles {
            handle.await.unwrap_or_else(|error| panic!("任务失败：{error}"));
        }

        let log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(log.len(), 16, "8 个任务各进出一次");
        for pair in log.chunks(2) {
            assert_eq!(pair, &["enter", "exit"][..], "闸门必须严格串行，不能交错");
        }
    }

    #[test]
    fn wire_events_produce_expected_pdu_counts() {
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(1920, 1080);

        let moved = encoder
            .encode_events(&[RdpInputEvent::MouseMove { x: 10, y: 20 }])
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(moved.len(), 1);

        // 坐标没变：只出按键 PDU。
        let clicked = encoder
            .encode_events(&[RdpInputEvent::MouseButton {
                button: RdpMouseButton::Left,
                pressed: true,
                x: 10,
                y: 20,
            }])
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(clicked.len(), 1);

        // 坐标变了：先补一条 move，再补滚轮。
        let wheeled = encoder
            .encode_events(&[RdpInputEvent::Wheel { x: 30, y: 40, delta_y: 120 }])
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(wheeled.len(), 2);

        let key_down = encoder
            .encode_events(&[RdpInputEvent::Key { code: "KeyA".to_owned(), pressed: true }])
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(key_down.len(), 1);

        let key_up = encoder
            .encode_events(&[RdpInputEvent::Key { code: "KeyA".to_owned(), pressed: false }])
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(key_up.len(), 1);

        // 一个字符 = 按下 + 抬起两条 Unicode 事件。
        let text = encoder
            .encode_events(&[RdpInputEvent::Text { text: "A".to_owned() }])
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(text.len(), 2);
    }

    #[test]
    fn wire_modifier_plus_letter_pairs_down_and_up() {
        let mut encoder = RdpInputEncoder::new();
        let events = [
            RdpInputEvent::Key { code: "ShiftLeft".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "KeyA".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "KeyA".to_owned(), pressed: false },
            RdpInputEvent::Key { code: "ShiftLeft".to_owned(), pressed: false },
        ];

        let encoded = encoder.encode_events(&events).unwrap_or_else(|error| panic!("{error}"));
        let keys = keyboard_events(&encoded);
        assert_eq!(keys.len(), 4);
        assert_eq!(
            keys.iter().map(|(_, code)| *code).collect::<Vec<_>>(),
            vec![0x2A, 0x1E, 0x1E, 0x2A]
        );
        assert!(!keys[0].0.contains(KeyboardFlags::RELEASE));
        assert!(!keys[1].0.contains(KeyboardFlags::RELEASE));
        assert!(keys[2].0.contains(KeyboardFlags::RELEASE));
        assert!(keys[3].0.contains(KeyboardFlags::RELEASE));
    }

    #[test]
    fn wire_wheel_negates_dom_delta_y() {
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(800, 600);

        // 浏览器向上滚 = deltaY 负 = RDP 正值（远离用户）。
        let up = encoder
            .encode_events(&[RdpInputEvent::Wheel { x: 1, y: 1, delta_y: -120 }])
            .unwrap_or_else(|error| panic!("{error}"));
        let pdu = match up.last() {
            Some(FastPathInputEvent::MouseEvent(pdu)) => pdu,
            other => panic!("期望 MouseEvent，实际 {other:?}"),
        };
        assert_eq!(pdu.number_of_wheel_rotation_units, 120);
        assert!(pdu.flags.contains(PointerFlags::VERTICAL_WHEEL));

        let down = encoder
            .encode_events(&[RdpInputEvent::Wheel { x: 1, y: 1, delta_y: 120 }])
            .unwrap_or_else(|error| panic!("{error}"));
        let pdu = match down.last() {
            Some(FastPathInputEvent::MouseEvent(pdu)) => pdu,
            other => panic!("期望 MouseEvent，实际 {other:?}"),
        };
        assert_eq!(pdu.number_of_wheel_rotation_units, -120);
        assert!(pdu.flags.contains(PointerFlags::VERTICAL_WHEEL));
    }

    #[test]
    fn wire_unknown_code_returns_chinese_error() {
        let mut encoder = RdpInputEncoder::new();
        let error = match encoder
            .encode_events(&[RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: true }])
        {
            Err(error) => error,
            Ok(events) => panic!("未知 code 应报错，实际产生 {} 条事件", events.len()),
        };
        assert!(error.contains("不支持的键盘 code"), "错误串应可读：{error}");
        assert!(error.contains("KeyÅ"));
    }

    #[test]
    fn serde_round_trip_matches_frontend_contract() {
        let json = r#"{"kind":"wheel","x":12,"y":34,"deltaY":-120}"#;
        let event: RdpInputEvent =
            serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(event, RdpInputEvent::Wheel { x: 12, y: 34, delta_y: -120 });

        let json = r#"{"kind":"mouseButton","button":"middle","pressed":true,"x":5,"y":6}"#;
        let event: RdpInputEvent =
            serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            event,
            RdpInputEvent::MouseButton {
                button: RdpMouseButton::Middle,
                pressed: true,
                x: 5,
                y: 6
            }
        );
    }

    #[test]
    fn serde_clamps_out_of_range_coordinates() {
        let json = r#"{"kind":"mouseMove","x":70000,"y":-3}"#;
        let event: RdpInputEvent =
            serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(event, RdpInputEvent::MouseMove { x: 65535, y: 0 });

        let json = r#"{"kind":"mouseMove","x":10.6,"y":20.4}"#;
        let event: RdpInputEvent =
            serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(event, RdpInputEvent::MouseMove { x: 11, y: 20 });
    }

    #[test]
    fn wire_semicolon_maps_to_symbol_scancode() {
        let mut encoder = RdpInputEncoder::new();
        let events = [
            RdpInputEvent::Key { code: "Semicolon".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "Semicolon".to_owned(), pressed: false },
        ];

        let encoded = encoder.encode_events(&events).unwrap_or_else(|error| panic!("{error}"));
        let keys = keyboard_events(&encoded);
        assert_eq!(keys.len(), 2, "按下 / 抬起各一条");
        assert_eq!(keys[0].1, 0x27, "分号在 Set 1 里是 0x27");
        assert!(!keys[0].0.contains(KeyboardFlags::EXTENDED), "分号不是扩展键");
        assert!(!keys[0].0.contains(KeyboardFlags::RELEASE));
        assert!(keys[1].0.contains(KeyboardFlags::RELEASE), "抬起必须置 RELEASE 位");
    }

    #[test]
    fn wire_capslock_maps_to_scancode() {
        let mut encoder = RdpInputEncoder::new();
        let encoded = encoder
            .encode_events(&[RdpInputEvent::Key { code: "CapsLock".to_owned(), pressed: true }])
            .unwrap_or_else(|error| panic!("{error}"));
        let keys = keyboard_events(&encoded);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].1, 0x3A, "CapsLock 在 Set 1 里是 0x3A");
        assert!(!keys[0].0.contains(KeyboardFlags::EXTENDED), "CapsLock 是普通键");
    }

    #[test]
    fn wire_numpad_digit_is_not_extended() {
        let mut encoder = RdpInputEncoder::new();
        let encoded = encoder
            .encode_events(&[RdpInputEvent::Key { code: "Numpad5".to_owned(), pressed: true }])
            .unwrap_or_else(|error| panic!("{error}"));
        let keys = keyboard_events(&encoded);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].1, 0x4C, "小键盘 5 在 Set 1 里是 0x4C");
        assert!(
            !keys[0].0.contains(KeyboardFlags::EXTENDED),
            "小键盘数字带扩展位会被远端当成方向键"
        );
    }

    #[test]
    fn wire_numpad_enter_is_extended() {
        let mut encoder = RdpInputEncoder::new();
        let encoded = encoder
            .encode_events(&[RdpInputEvent::Key { code: "NumpadEnter".to_owned(), pressed: true }])
            .unwrap_or_else(|error| panic!("{error}"));
        let keys = keyboard_events(&encoded);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].1, 0x1C, "小键盘 Enter 与主键盘 Enter 共用 0x1C");
        assert!(
            keys[0].0.contains(KeyboardFlags::EXTENDED),
            "小键盘 Enter 不带扩展位会被远端当成主键盘 Enter"
        );
    }

    #[test]
    fn wire_skips_unknown_code_and_keeps_rest() {
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(800, 600);
        let events = [
            RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: true },
            RdpInputEvent::MouseMove { x: 10, y: 20 },
            RdpInputEvent::Key { code: "Semicolon".to_owned(), pressed: true },
            RdpInputEvent::MouseMove { x: 30, y: 40 },
        ];

        let encoded = encoder
            .encode_events(&events)
            .unwrap_or_else(|error| panic!("混杂批次应成功，实际报错：{error}"));
        let keys = keyboard_events(&encoded);
        assert_eq!(keys.len(), 1, "未知 code 被跳过，只应剩分号这一条");
        assert_eq!(keys[0].1, 0x27);
        let mouse_count = encoded
            .iter()
            .filter(|event| matches!(event, FastPathInputEvent::MouseEvent(_)))
            .count();
        assert_eq!(mouse_count, 2, "两次移动到不同坐标都应产出鼠标事件，不能被未知 code 连带丢掉");
    }

    #[test]
    fn wire_all_unknown_codes_returns_error() {
        let mut encoder = RdpInputEncoder::new();
        let events = [
            RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: true },
            RdpInputEvent::Key { code: "KeyΩ".to_owned(), pressed: true },
        ];

        let error = match encoder.encode_events(&events) {
            Err(error) => error,
            Ok(encoded) => panic!("整批未知 code 应报错，实际产生 {} 条事件", encoded.len()),
        };
        assert!(error.contains("不支持的键盘 code"), "错误串应可读：{error}");
        assert!(error.contains("KeyÅ"), "错误串应回第一个被跳过的 code：{error}");
    }

    #[test]
    fn wheel_delta_y_accepts_floats_and_clamps_out_of_range() {
        let fractional: RdpInputEvent =
            serde_json::from_str(r#"{"kind":"wheel","x":12.4,"y":34.6,"deltaY":-12.7}"#)
                .expect("精密触控板浮点 deltaY 必须反序列化成功");
        assert_eq!(fractional, RdpInputEvent::Wheel { x: 12, y: 35, delta_y: -13 });

        let overflow: RdpInputEvent =
            serde_json::from_str(r#"{"kind":"wheel","x":0,"y":0,"deltaY":99999.9}"#)
                .expect("超大浮点 deltaY 应夹取到 i16::MAX");
        assert_eq!(overflow, RdpInputEvent::Wheel { x: 0, y: 0, delta_y: i16::MAX });

        let underflow: RdpInputEvent =
            serde_json::from_str(r#"{"kind":"wheel","x":0,"y":0,"deltaY":-99999.9}"#)
                .expect("超小浮点 deltaY 应夹取到 i16::MIN");
        assert_eq!(underflow, RdpInputEvent::Wheel { x: 0, y: 0, delta_y: i16::MIN });

        assert_eq!(clamp_wheel_delta(f64::NAN), 0);
        assert_eq!(clamp_wheel_delta(f64::INFINITY), 0);
    }
}
