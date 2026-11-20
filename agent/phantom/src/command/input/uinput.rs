//! `CommandInput` 的 uinput 回落实现：创建虚拟输入设备，直接把事件写进内核。
//!
//! # 为什么需要第二后端
//!
//! XTest 只能作用于 X11 / XWayland。纯 Wayland 原生会话里没有 X 服务器，
//! `XOpenDisplay` 必然失败，屏幕控制就完全失效。Linux 的 `uinput` 是内核提供的
//! 「用户态输入设备」接口：写进去的事件与真实键盘 / 鼠标完全等价，由 libinput
//! 交给当前焦点窗口，因此**不依赖图形协议**，Wayland、X11、甚至纯 tty 都能用。
//! `ydotool` 走的就是这条链路。
//!
//! # 权限
//!
//! `/dev/uinput` 默认只有 root 可写；普通用户需要加入 `input` 组并由 udev 放开
//! 权限，或者用 setcap 授权。打不开时把系统错误原样带回前端，不静默丢事件。
//!
//! # 内核版本
//!
//! 设备描述走 `UI_DEV_SETUP` / `UI_ABS_SETUP`（Linux 4.5 起）。更老的内核没有
//! 设置绝对坐标范围的接口，本模块直接报错；Phantom 的目标是 Debian 13 一类
//! 现代发行版，不为 2016 年以前的内核维护旧式 `uinput_user_dev` 写入路径。
//!
//! # 坐标
//!
//! 协议坐标本身就是 0..=65535 的归一化值，与 uinput 的 `ABS_X/ABS_Y` 量程
//! 完全一致，直接透传，不需要知道屏幕分辨率——这也是 Wayland 下唯一不依赖
//! 显示服务器查询的定位方式。

use std::ffi::CString;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Mutex, OnceLock};
use std::thread::sleep;
use std::time::Duration;

use red_cell_common::input::{InputBatch, InputEvent, MouseButton, VkKey};

use super::wheel_steps;

// ---------------------------------------------------------------------------
// uinput ioctl 常量
//
// libc 没有导出 uinput 的 ioctl 号，这里按 `linux/uinput.h` 的宏手工展开：
// _IO('U', n) = 0x5500 | n；_IOW('U', n, int) = 0x40045500 | n；
// UI_DEV_SETUP / UI_ABS_SETUP 的尺寸分别是 92 与 28 字节，对应 0x5c / 0x1c。
// ---------------------------------------------------------------------------

/// `UI_DEV_CREATE`：让内核正式注册设备。
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
/// `UI_DEV_DESTROY`：卸载本进程创建的虚拟设备。
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
/// `UI_DEV_SETUP`：写入设备名与厂商/产品号（参数是 `uinput_setup`）。
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
/// `UI_ABS_SETUP`：写入某个绝对轴的范围（参数是 `uinput_abs_setup`）。
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
/// `UI_SET_EVBIT`：声明设备会产生哪一类事件（EV_KEY / EV_REL / ...）。
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
/// `UI_SET_KEYBIT`：声明设备具备哪个按键 / 鼠标按钮。
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
/// `UI_SET_RELBIT`：声明设备具备哪个相对轴。
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
/// `UI_SET_ABSBIT`：声明设备具备哪个绝对轴。
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;

/// uinput 设备节点路径。
const UINPUT_PATH: &str = "/dev/uinput";

/// 虚拟设备名。出现在 `libinput list-devices` / `xinput list` 里，便于现场排查。
const UINPUT_DEVICE_NAME: &str = "phantom-remote";

/// `uinput_setup.name` 的容量，出处 `linux/uinput.h` 的 `UINPUT_MAX_NAME_SIZE`。
const UINPUT_MAX_NAME_SIZE: usize = 80;

/// 设备名必须能完整放进内核字段；超长会被静默截断，这里在编译期钉死。
const _: () = assert!(UINPUT_DEVICE_NAME.len() < UINPUT_MAX_NAME_SIZE);

/// 总线类型 USB，出处 `linux/input.h` 的 `BUS_USB`。
const BUS_USB: u16 = 0x03;
/// 虚拟厂商号。取一个不与常见硬件冲突的值即可，仅用于设备识别。
const UINPUT_VENDOR_ID: u16 = 0x1209;
/// 虚拟产品号，与厂商号一起构成 `input_id`。
const UINPUT_PRODUCT_ID: u16 = 0x0001;
/// 设备版本号，同样只用于识别。
const UINPUT_DEVICE_VERSION: u16 = 1;

/// 绝对轴量程下界：协议归一化坐标从 0 开始。
const ABS_RANGE_MIN: i32 = 0;

/// 绝对轴量程上界。等于协议归一化坐标上限 `INPUT_COORD_MAX`（`u16::MAX`），
/// 因此 `MouseMoveAbsolute` 的坐标可以原样写进 `ABS_X/ABS_Y`，不必知道分辨率。
const ABS_RANGE_MAX: i32 = u16::MAX as i32;

/// `UI_DEV_CREATE` 之后等待 udev / libinput 认领设备的时间。
///
/// 太短会在设备尚未被合成器接管时写事件，事件被直接丢弃；100 ms 对交互无感知，
/// 且只在进程第一次注入时付一次。
const DEVICE_SETTLE_DELAY: Duration = Duration::from_millis(100);

// 事件类型与同步码，出处 `linux/input-event-codes.h`。
/// 同步事件组。
pub(super) const EV_SYN: u16 = 0x00;
/// 按键 / 鼠标按钮事件。
pub(super) const EV_KEY: u16 = 0x01;
/// 相对轴事件（相对移动、滚轮）。
pub(super) const EV_REL: u16 = 0x02;
/// 绝对轴事件（绝对定位）。
pub(super) const EV_ABS: u16 = 0x03;
/// `SYN_REPORT`：把前面累积的事件作为一组提交。
pub(super) const SYN_REPORT: u16 = 0x00;

/// `EV_KEY` 的 value：按下。
const KEY_STATE_PRESSED: i32 = 1;
/// `EV_KEY` 的 value：抬起。
const KEY_STATE_RELEASED: i32 = 0;

/// `input_event.time` 的占位值：uinput 不读时间戳，填 0 由内核补当前时间。
const ZERO_TIMEVAL: libc::timeval = libc::timeval { tv_sec: 0, tv_usec: 0 };

/// 相对轴：水平位移。
const REL_X: u16 = 0x00;
/// 相对轴：垂直位移。
const REL_Y: u16 = 0x01;
/// 相对轴：水平滚轮。
const REL_HWHEEL: u16 = 0x06;
/// 相对轴：垂直滚轮（正值向上）。
pub(super) const REL_WHEEL: u16 = 0x08;

/// 绝对轴：屏幕 X。
pub(super) const ABS_X: u16 = 0x00;
/// 绝对轴：屏幕 Y。
pub(super) const ABS_Y: u16 = 0x01;

/// 鼠标按钮：左键。
pub(super) const BTN_LEFT: u16 = 0x110;
/// 鼠标按钮：右键。
const BTN_RIGHT: u16 = 0x111;
/// 鼠标按钮：中键。
const BTN_MIDDLE: u16 = 0x112;
/// 鼠标按钮：侧键 X1。
const BTN_SIDE: u16 = 0x113;
/// 鼠标按钮：侧键 X2。
const BTN_EXTRA: u16 = 0x114;

// 键盘键码，出处 `linux/input-event-codes.h`。KEY_* 与 ASCII 无关，必须逐个钉死。

/// Esc。
const KEY_ESC: u16 = 1;
/// 主键盘 1。数字 1..=9 连续落在 2..=10。
const KEY_1: u16 = 2;
/// 主键盘 0，落在 11（与 1..=9 的连号段断开）。
const KEY_0: u16 = 11;

// 字母区按物理矩阵排列（QWERTY 顺序），不是字母序：A=30、B=48、Z=44。
// 写错一个就会表现为「按 A 出 Q」，因此全部具名并逐条注释。
/// 字母 A。
const KEY_A: u16 = 30;
/// 字母 B。
const KEY_B: u16 = 48;
/// 字母 C。
const KEY_C: u16 = 46;
/// 字母 D。
const KEY_D: u16 = 32;
/// 字母 E。
const KEY_E: u16 = 18;
/// 字母 F。
const KEY_F: u16 = 33;
/// 字母 G。
const KEY_G: u16 = 34;
/// 字母 H。
const KEY_H: u16 = 35;
/// 字母 I。
const KEY_I: u16 = 23;
/// 字母 J。
const KEY_J: u16 = 36;
/// 字母 K。
const KEY_K: u16 = 37;
/// 字母 L。
const KEY_L: u16 = 38;
/// 字母 M。
const KEY_M: u16 = 50;
/// 字母 N。
const KEY_N: u16 = 49;
/// 字母 O。
const KEY_O: u16 = 24;
/// 字母 P。
const KEY_P: u16 = 25;
/// 字母 Q。
const KEY_Q: u16 = 16;
/// 字母 R。
const KEY_R: u16 = 19;
/// 字母 S。
const KEY_S: u16 = 31;
/// 字母 T。
const KEY_T: u16 = 20;
/// 字母 U。
const KEY_U: u16 = 22;
/// 字母 V。
const KEY_V: u16 = 47;
/// 字母 W。
const KEY_W: u16 = 17;
/// 字母 X。
const KEY_X: u16 = 45;
/// 字母 Y。
const KEY_Y: u16 = 21;
/// 字母 Z。
const KEY_Z: u16 = 44;

// 符号区（与字母同属物理矩阵，编号同样不连续）。
/// 减号 / 下划线。
const KEY_MINUS: u16 = 12;
/// 等号 / 加号。
const KEY_EQUAL: u16 = 13;
/// 左方括号 / 左花括号。
const KEY_LEFTBRACE: u16 = 26;
/// 右方括号 / 右花括号。
const KEY_RIGHTBRACE: u16 = 27;
/// 分号 / 冒号。
const KEY_SEMICOLON: u16 = 39;
/// 单引号 / 双引号。
const KEY_APOSTROPHE: u16 = 40;
/// 反引号 / 波浪号。
const KEY_GRAVE: u16 = 41;
/// 反斜杠 / 竖线。
const KEY_BACKSLASH: u16 = 43;
/// 逗号 / 小于号。
const KEY_COMMA: u16 = 51;
/// 句点 / 大于号。
const KEY_DOT: u16 = 52;
/// 斜杠 / 问号。
const KEY_SLASH: u16 = 53;

/// 退格。
const KEY_BACKSPACE: u16 = 14;
/// Tab。
const KEY_TAB: u16 = 15;
/// 回车。
pub(super) const KEY_ENTER: u16 = 28;
/// 左 Ctrl。
const KEY_LEFTCTRL: u16 = 29;
/// 左 Shift。
const KEY_LEFTSHIFT: u16 = 42;
/// 右 Shift。
const KEY_RIGHTSHIFT: u16 = 54;
/// 左 Alt。
const KEY_LEFTALT: u16 = 56;
/// 右 Ctrl。
const KEY_RIGHTCTRL: u16 = 97;
/// 右 Alt（AltGr）。
const KEY_RIGHTALT: u16 = 100;
/// 左 Meta（Win / Super）。
const KEY_LEFTMETA: u16 = 125;
/// 右 Meta。
const KEY_RIGHTMETA: u16 = 126;
/// 空格。
const KEY_SPACE: u16 = 57;
/// CapsLock。
const KEY_CAPSLOCK: u16 = 58;
/// NumLock。
const KEY_NUMLOCK: u16 = 69;
/// ScrollLock。
const KEY_SCROLLLOCK: u16 = 70;
/// PrintScreen。
const KEY_SYSRQ: u16 = 99;
/// Pause。
const KEY_PAUSE: u16 = 119;
/// 菜单键（ContextMenu）。
const KEY_MENU: u16 = 139;
/// 方向键左。
const KEY_LEFT: u16 = 105;
/// 方向键上。
const KEY_UP: u16 = 103;
/// 方向键右。
const KEY_RIGHT: u16 = 106;
/// 方向键下。
const KEY_DOWN: u16 = 108;
/// Home。
const KEY_HOME: u16 = 102;
/// End。
const KEY_END: u16 = 107;
/// PageUp。
const KEY_PAGEUP: u16 = 104;
/// PageDown。
const KEY_PAGEDOWN: u16 = 109;
/// Insert。
const KEY_INSERT: u16 = 110;
/// Delete。
const KEY_DELETE: u16 = 111;
/// F1（F1..=F10 连续 59..=68）。
const KEY_F1: u16 = 59;
/// F10。
const KEY_F10: u16 = 68;
/// F11（F11 / F12 与 F1..F10 之间隔着一段保留编号）。
const KEY_F11: u16 = 87;
/// F12。
const KEY_F12: u16 = 88;

/// 主键盘数字 `digit`（1..=9）的 keycode。
///
/// 1 落在 2，9 落在 10，连号；0 单独落在 11，不能套这个公式。
const fn digit_keycode(digit: u16) -> u16 {
    KEY_1 + (digit - 1)
}

/// 额外需要声明能力的符号键（只出现在文本注入里，`VkKey` 枚举没有对应项）。
const ASCII_EXTRA_KEYCODES: [u16; 11] = [
    KEY_MINUS,
    KEY_EQUAL,
    KEY_LEFTBRACE,
    KEY_RIGHTBRACE,
    KEY_BACKSLASH,
    KEY_SEMICOLON,
    KEY_APOSTROPHE,
    KEY_GRAVE,
    KEY_COMMA,
    KEY_DOT,
    KEY_SLASH,
];

/// 需要声明能力的鼠标按钮。
const MOUSE_BUTTON_CODES: [u16; 5] = [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA];

/// 需要声明能力的相对轴。
const REL_AXES: [u16; 4] = [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL];

/// 需要声明能力的绝对轴。
const ABS_AXES: [u16; 2] = [ABS_X, ABS_Y];

/// `UI_DEV_SETUP` 的参数结构，出处 `linux/uinput.h` 的 `struct uinput_setup`。
#[repr(C)]
struct UinputSetup {
    /// 设备身份：总线类型与厂商 / 产品 / 版本号。
    id: libc::input_id,
    /// 设备名，UTF-8 字节序列，不足部分补 0。
    name: [libc::c_char; UINPUT_MAX_NAME_SIZE],
    /// 力反馈效果上限；本设备不提供力反馈，填 0。
    ff_effects_max: u32,
}

/// `UI_ABS_SETUP` 的参数结构，出处 `linux/uinput.h` 的 `struct uinput_abs_setup`。
///
/// 内核按 4 字节对齐读取 `absinfo`，因此 `code` 后面有 2 字节显式填充，
/// 不能省，否则传进去的 `absinfo` 会错位。
#[repr(C)]
struct UinputAbsSetup {
    /// 轴编号（ABS_X / ABS_Y）。
    code: u16,
    /// 对齐填充，恒为 0。
    _pad: u16,
    /// 轴属性：范围、模糊值、平滑值、分辨率。
    absinfo: libc::input_absinfo,
}
// ---------------------------------------------------------------------------
// 设备层
// ---------------------------------------------------------------------------

/// 进程内唯一的虚拟输入设备槽位。
///
/// 设备创建要写一串 ioctl 并等 udev 认领，按批次反复创建既慢又会刷出大量
/// `/dev/input/event*` 节点。这里只在第一次回落时创建一次；写入失败时把槽位
/// 清空，下一批重新创建，避免死文件描述符把后续输入全部卡住。
static DEVICE: OnceLock<Mutex<Option<UinputDevice>>> = OnceLock::new();

/// 虚拟输入设备句柄。
struct UinputDevice {
    /// `/dev/uinput` 的文件描述符；Drop 时通过 `UI_DEV_DESTROY` 注销设备。
    fd: OwnedFd,
}

impl UinputDevice {
    /// 打开 `/dev/uinput` 并注册一台键盘 + 鼠标复合设备。
    ///
    /// 失败原因原样带回：最常见的是权限（需要 root 或 `input` 组）和内核
    /// 不支持 `UI_DEV_SETUP`（4.5 以前）。两条路径都会在错误文案里写清。
    fn create() -> Result<Self, String> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(UINPUT_PATH)
            .map_err(|error| {
            format!("uinput 不可用: /dev/uinput 打不开（需要 root 或 input 组）: {error}")
        })?;
        let device = Self { fd: OwnedFd::from(file) };
        device.declare_capabilities()?;
        device.register_device()?;
        // 内核注册完成后 udev / libinput 还需要一点时间接管；过早写事件会被丢弃。
        sleep(DEVICE_SETTLE_DELAY);
        Ok(device)
    }

    /// 声明设备会产生的事件类型与具体键位。
    ///
    /// 必须在 `UI_DEV_SETUP` 之前一次性声明齐：设备注册后再补能力，已打开的
    /// 合成器不会重新读取，表现为「设备存在但某些键不生效」。
    fn declare_capabilities(&self) -> Result<(), String> {
        // 事件大类：按键、相对轴、绝对轴。
        ioctl_int(&self.fd, UI_SET_EVBIT, i32::from(EV_KEY))?;
        ioctl_int(&self.fd, UI_SET_EVBIT, i32::from(EV_REL))?;
        ioctl_int(&self.fd, UI_SET_EVBIT, i32::from(EV_ABS))?;

        // `VkKey::ALL` 里所有逻辑键都必须有落点，否则键盘注入会在运行期报错。
        for key in VkKey::ALL {
            let code = vk_to_keycode(*key)
                .ok_or_else(|| format!("内部错误: 逻辑键 {key:?} 没有 uinput 键码"))?;
            ioctl_int(&self.fd, UI_SET_KEYBIT, i32::from(code))?;
        }
        // 文本注入会用到的符号键，`VkKey` 枚举里没有对应项。
        for code in ASCII_EXTRA_KEYCODES {
            ioctl_int(&self.fd, UI_SET_KEYBIT, i32::from(code))?;
        }
        // 鼠标按钮。
        for code in MOUSE_BUTTON_CODES {
            ioctl_int(&self.fd, UI_SET_KEYBIT, i32::from(code))?;
        }

        // 相对轴：移动与滚轮。
        for axis in REL_AXES {
            ioctl_int(&self.fd, UI_SET_RELBIT, i32::from(axis))?;
        }
        // 绝对轴：协议坐标 0..=65535 直通 ABS_X / ABS_Y。
        for axis in ABS_AXES {
            ioctl_int(&self.fd, UI_SET_ABSBIT, i32::from(axis))?;
            let abs_setup = UinputAbsSetup {
                code: axis,
                _pad: 0,
                absinfo: libc::input_absinfo {
                    value: 0,
                    minimum: ABS_RANGE_MIN,
                    maximum: ABS_RANGE_MAX,
                    fuzz: 0,
                    flat: 0,
                    resolution: 0,
                },
            };
            ioctl_ptr(&self.fd, UI_ABS_SETUP, &abs_setup)?;
        }

        Ok(())
    }

    /// 写入设备身份并让内核正式注册。
    fn register_device(&self) -> Result<(), String> {
        // `uinput_setup.name` 是定长 C 字符数组；CString 保证末尾有 NUL。
        let name =
            CString::new(UINPUT_DEVICE_NAME).map_err(|_| "uinput 设备名含 NUL 字节".to_string())?;
        let mut name_field = [0 as libc::c_char; UINPUT_MAX_NAME_SIZE];
        for (slot, byte) in name_field.iter_mut().zip(name.as_bytes_with_nul()) {
            *slot = *byte as libc::c_char;
        }

        let setup = UinputSetup {
            id: libc::input_id {
                bustype: BUS_USB,
                vendor: UINPUT_VENDOR_ID,
                product: UINPUT_PRODUCT_ID,
                version: UINPUT_DEVICE_VERSION,
            },
            name: name_field,
            ff_effects_max: 0,
        };
        ioctl_ptr(&self.fd, UI_DEV_SETUP, &setup)?;
        ioctl_int(&self.fd, UI_DEV_CREATE, 0)?;
        Ok(())
    }

    /// 把一组 `input_event` 完整写进内核。
    ///
    /// `write(2)` 可能短写（虽然 uinput 设备上极少见），这里循环补齐；
    /// 返回 0 字节视为异常，不静默吞掉。
    fn write_events(&mut self, events: &[libc::input_event]) -> Result<(), String> {
        if events.is_empty() {
            return Ok(());
        }
        // SAFETY: `input_event` 是 repr(C) 的纯数据，按字节视图读取整片连续数组合法；
        // 切片在函数期间保持有效。
        let bytes = unsafe {
            std::slice::from_raw_parts(events.as_ptr().cast::<u8>(), std::mem::size_of_val(events))
        };
        let mut written = 0usize;
        while written < bytes.len() {
            // SAFETY: fd 有效且以写方式打开；缓冲区指针和剩余长度都来自同一片字节切片。
            let result = unsafe {
                libc::write(
                    self.fd.as_raw_fd(),
                    bytes[written..].as_ptr().cast::<libc::c_void>(),
                    bytes.len() - written,
                )
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("写入 uinput 设备失败: {error}"));
            }
            if result == 0 {
                return Err("写入 uinput 设备返回 0 字节".to_string());
            }
            written += result as usize;
        }
        Ok(())
    }
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        // SAFETY: fd 在结构体存活期间始终有效；UI_DEV_DESTROY 不读取额外内存。
        let result = unsafe { libc::ioctl(self.fd.as_raw_fd(), UI_DEV_DESTROY) };
        if result == -1 {
            tracing::debug!(
                error = %io::Error::last_os_error(),
                "注销 uinput 虚拟输入设备失败"
            );
        }
    }
}

/// 带整型参数的 ioctl 包装。
fn ioctl_int(fd: &OwnedFd, request: libc::c_ulong, value: i32) -> Result<(), String> {
    // SAFETY: request 都是本文件定义的 UI_SET_* / UI_DEV_*；参数按 Linux uinput
    // 头文件的约定是 int。fd 在调用期间有效。
    let result = unsafe { libc::ioctl(fd.as_raw_fd(), request, value as libc::c_int) };
    if result == -1 {
        return Err(format!("uinput ioctl 0x{request:08X} 失败: {}", io::Error::last_os_error()));
    }
    Ok(())
}

/// 带结构体指针参数的 ioctl 包装。
fn ioctl_ptr<T>(fd: &OwnedFd, request: libc::c_ulong, value: &T) -> Result<(), String> {
    // SAFETY: 调用方保证 `value` 的布局与内核期望的 uinput_setup / uinput_abs_setup
    // 一致；引用在 ioctl 调用期间有效。
    let result = unsafe { libc::ioctl(fd.as_raw_fd(), request, value as *const T) };
    if result == -1 {
        return Err(format!("uinput ioctl 0x{request:08X} 失败: {}", io::Error::last_os_error()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 注入
// ---------------------------------------------------------------------------

/// 用 uinput 后端注入整批事件。
///
/// 第一次调用会创建虚拟设备；设备创建失败或写入失败都返回错误，由父模块
/// 合并成 `XTest 失败: ...; uinput 失败: ...` 报给前端。
pub(super) fn inject_batch(batch: &InputBatch) -> Result<(), String> {
    if batch.events.is_empty() {
        return Ok(());
    }

    let slot = DEVICE.get_or_init(|| Mutex::new(None));
    // 锁中毒说明上一次注入线程 panic；设备 fd 仍可复用，取回内部值继续跑。
    let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.is_none() {
        // 先建再打日志：创建失败时不该留下「已改用 uinput」的误导。
        let device = UinputDevice::create()?;
        tracing::info!(device = UINPUT_DEVICE_NAME, "XTest 不可用，已创建 uinput 虚拟输入设备");
        *guard = Some(device);
    }

    let mut events = Vec::with_capacity(batch.events.len() * EVENTS_PER_INPUT_EVENT);
    encode_batch(batch, &mut events)?;

    let device = guard.as_mut().ok_or_else(|| "uinput 设备初始化失败".to_string())?;
    match device.write_events(&events) {
        Ok(()) => {
            tracing::debug!(seq = batch.seq, events = batch.events.len(), "uinput 输入批次已写入");
            Ok(())
        }
        Err(error) => {
            // 死 fd 会让后续每一批都失败；丢弃设备，下一批重建。
            *guard = None;
            tracing::warn!(%error, "uinput 写入失败，已丢弃虚拟设备");
            Err(error)
        }
    }
}

/// 把协议事件翻译成内核 `input_event` 序列。
pub(super) fn encode_batch(
    batch: &InputBatch,
    events: &mut Vec<libc::input_event>,
) -> Result<(), String> {
    for event in &batch.events {
        match event {
            InputEvent::MouseMoveAbsolute { x, y } => {
                push_event(events, EV_ABS, ABS_X, i32::from(*x));
                push_event(events, EV_ABS, ABS_Y, i32::from(*y));
                push_sync(events);
            }
            InputEvent::MouseMoveRelative { dx, dy } => {
                push_event(events, EV_REL, REL_X, i32::from(*dx));
                push_event(events, EV_REL, REL_Y, i32::from(*dy));
                push_sync(events);
            }
            InputEvent::MouseButton { button, down } => {
                let code = mouse_button_code(*button);
                push_event(events, EV_KEY, code, key_state(*down));
                push_sync(events);
            }
            InputEvent::Wheel { delta } => {
                let steps = wheel_steps(*delta);
                if steps == 0 {
                    continue;
                }
                // 协议正数向上；Linux REL_WHEEL 也是正数向上，符号直接保留。
                let value = if *delta > 0 { steps } else { -steps };
                push_event(events, EV_REL, REL_WHEEL, value);
                push_sync(events);
            }
            InputEvent::Key { vk, down } => {
                let key = VkKey::from_vk(*vk)
                    .ok_or_else(|| format!("uinput 不支持的虚拟键码 0x{vk:04X}"))?;
                let code = vk_to_keycode(key)
                    .ok_or_else(|| format!("uinput 不支持的虚拟键码 0x{vk:04X}"))?;
                push_event(events, EV_KEY, code, key_state(*down));
                push_sync(events);
            }
            InputEvent::Text { text } => encode_text(text, events)?,
        }
    }
    Ok(())
}

/// 文本按字符逐个转成「按下 + 抬起」；需要 Shift 的符号自动夹上左 Shift。
///
/// 这里按物理 QWERTY 键位映射，不查询当前 XKB 布局。非 ASCII 字符无法用
/// 键码表达，直接报错而不是静默丢弃。
pub(super) fn encode_text(text: &str, events: &mut Vec<libc::input_event>) -> Result<(), String> {
    for character in text.chars() {
        let (code, needs_shift) = char_to_keycode(character)
            .ok_or_else(|| format!("uinput 后端暂不支持非 ASCII 文本注入（字符 {character:?}）"))?;
        if needs_shift {
            push_event(events, EV_KEY, KEY_LEFTSHIFT, KEY_STATE_PRESSED);
        }
        push_event(events, EV_KEY, code, KEY_STATE_PRESSED);
        push_event(events, EV_KEY, code, KEY_STATE_RELEASED);
        if needs_shift {
            push_event(events, EV_KEY, KEY_LEFTSHIFT, KEY_STATE_RELEASED);
        }
        push_sync(events);
    }
    Ok(())
}

/// 构造一条 `input_event` 并追加到批次。
fn push_event(events: &mut Vec<libc::input_event>, type_: u16, code: u16, value: i32) {
    events.push(libc::input_event { time: ZERO_TIMEVAL, type_, code, value });
}

/// 追加 `SYN_REPORT`，把前面同一逻辑事件的多条轴 / 按键事件提交给内核。
fn push_sync(events: &mut Vec<libc::input_event>) {
    push_event(events, EV_SYN, SYN_REPORT, 0);
}

/// `down` 转成 EV_KEY 的 value。
const fn key_state(down: bool) -> i32 {
    if down { KEY_STATE_PRESSED } else { KEY_STATE_RELEASED }
}

/// 协议鼠标按钮 → Linux `BTN_*`。
fn mouse_button_code(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => BTN_RIGHT,
        MouseButton::Middle => BTN_MIDDLE,
        MouseButton::X1 => BTN_SIDE,
        MouseButton::X2 => BTN_EXTRA,
    }
}

// ---------------------------------------------------------------------------
// 键位映射
// ---------------------------------------------------------------------------

/// 逻辑键 → Linux keycode。
///
/// 字母按物理 QWERTY 矩阵编号，不是字母序（A=30、Z=44）；F1..=F10 连续，
/// F11 / F12 另起一段。返回 `Option` 是为了与文本映射保持同一接口，
/// 当前 [`VkKey::ALL`] 中每一项都有对应键码。
pub(super) fn vk_to_keycode(vk: VkKey) -> Option<u16> {
    let code = match vk {
        VkKey::A => KEY_A,
        VkKey::B => KEY_B,
        VkKey::C => KEY_C,
        VkKey::D => KEY_D,
        VkKey::E => KEY_E,
        VkKey::F => KEY_F,
        VkKey::G => KEY_G,
        VkKey::H => KEY_H,
        VkKey::I => KEY_I,
        VkKey::J => KEY_J,
        VkKey::K => KEY_K,
        VkKey::L => KEY_L,
        VkKey::M => KEY_M,
        VkKey::N => KEY_N,
        VkKey::O => KEY_O,
        VkKey::P => KEY_P,
        VkKey::Q => KEY_Q,
        VkKey::R => KEY_R,
        VkKey::S => KEY_S,
        VkKey::T => KEY_T,
        VkKey::U => KEY_U,
        VkKey::V => KEY_V,
        VkKey::W => KEY_W,
        VkKey::X => KEY_X,
        VkKey::Y => KEY_Y,
        VkKey::Z => KEY_Z,
        VkKey::Digit0 => KEY_0,
        VkKey::Digit1 => digit_keycode(1),
        VkKey::Digit2 => digit_keycode(2),
        VkKey::Digit3 => digit_keycode(3),
        VkKey::Digit4 => digit_keycode(4),
        VkKey::Digit5 => digit_keycode(5),
        VkKey::Digit6 => digit_keycode(6),
        VkKey::Digit7 => digit_keycode(7),
        VkKey::Digit8 => digit_keycode(8),
        VkKey::Digit9 => digit_keycode(9),
        VkKey::F1 => function_keycode(1),
        VkKey::F2 => function_keycode(2),
        VkKey::F3 => function_keycode(3),
        VkKey::F4 => function_keycode(4),
        VkKey::F5 => function_keycode(5),
        VkKey::F6 => function_keycode(6),
        VkKey::F7 => function_keycode(7),
        VkKey::F8 => function_keycode(8),
        VkKey::F9 => function_keycode(9),
        VkKey::F10 => function_keycode(10),
        VkKey::F11 => KEY_F11,
        VkKey::F12 => KEY_F12,
        VkKey::ArrowLeft => KEY_LEFT,
        VkKey::ArrowUp => KEY_UP,
        VkKey::ArrowRight => KEY_RIGHT,
        VkKey::ArrowDown => KEY_DOWN,
        // 通用修饰键没有左右之分，统一落到左键；右修饰键有独立变体。
        VkKey::Shift | VkKey::LeftShift => KEY_LEFTSHIFT,
        VkKey::Control | VkKey::LeftControl => KEY_LEFTCTRL,
        VkKey::Alt | VkKey::LeftAlt => KEY_LEFTALT,
        VkKey::RightShift => KEY_RIGHTSHIFT,
        VkKey::RightControl => KEY_RIGHTCTRL,
        VkKey::RightAlt => KEY_RIGHTALT,
        VkKey::LeftWindows => KEY_LEFTMETA,
        VkKey::RightWindows => KEY_RIGHTMETA,
        VkKey::Backspace => KEY_BACKSPACE,
        VkKey::Tab => KEY_TAB,
        VkKey::Enter => KEY_ENTER,
        VkKey::Escape => KEY_ESC,
        VkKey::Space => KEY_SPACE,
        VkKey::PageUp => KEY_PAGEUP,
        VkKey::PageDown => KEY_PAGEDOWN,
        VkKey::End => KEY_END,
        VkKey::Home => KEY_HOME,
        VkKey::Insert => KEY_INSERT,
        VkKey::Delete => KEY_DELETE,
        VkKey::CapsLock => KEY_CAPSLOCK,
        VkKey::NumLock => KEY_NUMLOCK,
        VkKey::ScrollLock => KEY_SCROLLLOCK,
        VkKey::PrintScreen => KEY_SYSRQ,
        VkKey::Pause => KEY_PAUSE,
        VkKey::ContextMenu => KEY_MENU,
    };
    Some(code)
}

/// F1..=F10 的 keycode：59..=68 连续。
const fn function_keycode(number: u16) -> u16 {
    KEY_F1 + (number - 1)
}

// 编译期钉住公式两端与逐个常量一致；写错偏移会直接编译失败，而不是运行时才发现。
const _: () = assert!(function_keycode(1) == KEY_F1);
const _: () = assert!(function_keycode(10) == KEY_F10);

/// ASCII 字符 → (keycode, 是否需要 Shift)。
///
/// 只覆盖美式 QWERTY 可打出的字符；非 ASCII 返回 `None`，由调用方报错。
pub(super) fn char_to_keycode(character: char) -> Option<(u16, bool)> {
    if character.is_ascii_lowercase() {
        return letter_keycode(character).map(|code| (code, false));
    }
    if character.is_ascii_uppercase() {
        return letter_keycode(character.to_ascii_lowercase()).map(|code| (code, true));
    }

    let mapping = match character {
        '1' => (digit_keycode(1), false),
        '2' => (digit_keycode(2), false),
        '3' => (digit_keycode(3), false),
        '4' => (digit_keycode(4), false),
        '5' => (digit_keycode(5), false),
        '6' => (digit_keycode(6), false),
        '7' => (digit_keycode(7), false),
        '8' => (digit_keycode(8), false),
        '9' => (digit_keycode(9), false),
        '0' => (KEY_0, false),
        '!' => (digit_keycode(1), true),
        '@' => (digit_keycode(2), true),
        '#' => (digit_keycode(3), true),
        '$' => (digit_keycode(4), true),
        '%' => (digit_keycode(5), true),
        '^' => (digit_keycode(6), true),
        '&' => (digit_keycode(7), true),
        '*' => (digit_keycode(8), true),
        '(' => (digit_keycode(9), true),
        ')' => (KEY_0, true),
        '-' => (KEY_MINUS, false),
        '_' => (KEY_MINUS, true),
        '=' => (KEY_EQUAL, false),
        '+' => (KEY_EQUAL, true),
        '[' => (KEY_LEFTBRACE, false),
        '{' => (KEY_LEFTBRACE, true),
        ']' => (KEY_RIGHTBRACE, false),
        '}' => (KEY_RIGHTBRACE, true),
        '\\' => (KEY_BACKSLASH, false),
        '|' => (KEY_BACKSLASH, true),
        ';' => (KEY_SEMICOLON, false),
        ':' => (KEY_SEMICOLON, true),
        '\'' => (KEY_APOSTROPHE, false),
        '"' => (KEY_APOSTROPHE, true),
        '`' => (KEY_GRAVE, false),
        '~' => (KEY_GRAVE, true),
        ',' => (KEY_COMMA, false),
        '<' => (KEY_COMMA, true),
        '.' => (KEY_DOT, false),
        '>' => (KEY_DOT, true),
        '/' => (KEY_SLASH, false),
        '?' => (KEY_SLASH, true),
        ' ' => (KEY_SPACE, false),
        '\n' | '\r' => (KEY_ENTER, false),
        '\t' => (KEY_TAB, false),
        _ => return None,
    };
    Some(mapping)
}

/// 小写字母 → keycode；非字母返回 `None`。
fn letter_keycode(character: char) -> Option<u16> {
    let code = match character {
        'a' => KEY_A,
        'b' => KEY_B,
        'c' => KEY_C,
        'd' => KEY_D,
        'e' => KEY_E,
        'f' => KEY_F,
        'g' => KEY_G,
        'h' => KEY_H,
        'i' => KEY_I,
        'j' => KEY_J,
        'k' => KEY_K,
        'l' => KEY_L,
        'm' => KEY_M,
        'n' => KEY_N,
        'o' => KEY_O,
        'p' => KEY_P,
        'q' => KEY_Q,
        'r' => KEY_R,
        's' => KEY_S,
        't' => KEY_T,
        'u' => KEY_U,
        'v' => KEY_V,
        'w' => KEY_W,
        'x' => KEY_X,
        'y' => KEY_Y,
        'z' => KEY_Z,
        _ => return None,
    };
    Some(code)
}

/// 估算每条协议事件展开成多少条 `input_event`，用于预分配。
///
/// 文本事件按字符可能展开成 4 条按键 + 1 条同步；这里取一个宽松常数，
/// 只影响容量，不影响正确性。
const EVENTS_PER_INPUT_EVENT: usize = 8;
