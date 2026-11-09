//! Windows 虚拟键码（VK）与内部逻辑键名的双向映射。
//!
//! 2600 协议里的键盘事件统一携带 Windows VK 码（`u16`）。本模块给出
//! master / agent 共用的「逻辑键名 ↔ VK」表：
//! - master 侧把前端传来的逻辑键名翻译成 VK 再编码；
//! - Windows agent 侧可以直接把 VK 交给 `SendInput`，无需再查表；
//! - Linux agent 侧再用另一张 VK → `KEY_*` 表落到 uinput。
//!
//! 文档 `docs/PLAN-SMARTLINK-V1.md` §3.4 曾把 Linux 侧映射表规划到
//! `common/src/screen/input_keymap.rs`；M4-I1 的改动范围限定在
//! `common/src/input/`，因此逻辑键名与 VK 表先落在本文件，后续由
//! screen / agent 侧直接复用，避免再维护第二份 VK 常量。

// 以下常量均为 Windows 虚拟键码（`WinUser.h` 的 `VK_*` 宏），
// 单位是无符号 16 位键码值（不是扫描码）。协议统一使用这套编码，
// 因此这里逐个命名，避免在映射逻辑里散落裸数字。
/// 字母 A 键。
pub const VK_A: u16 = 0x41;
/// 字母 B 键。
pub const VK_B: u16 = 0x42;
/// 字母 C 键。
pub const VK_C: u16 = 0x43;
/// 字母 D 键。
pub const VK_D: u16 = 0x44;
/// 字母 E 键。
pub const VK_E: u16 = 0x45;
/// 字母 F 键。
pub const VK_F: u16 = 0x46;
/// 字母 G 键。
pub const VK_G: u16 = 0x47;
/// 字母 H 键。
pub const VK_H: u16 = 0x48;
/// 字母 I 键。
pub const VK_I: u16 = 0x49;
/// 字母 J 键。
pub const VK_J: u16 = 0x4A;
/// 字母 K 键。
pub const VK_K: u16 = 0x4B;
/// 字母 L 键。
pub const VK_L: u16 = 0x4C;
/// 字母 M 键。
pub const VK_M: u16 = 0x4D;
/// 字母 N 键。
pub const VK_N: u16 = 0x4E;
/// 字母 O 键。
pub const VK_O: u16 = 0x4F;
/// 字母 P 键。
pub const VK_P: u16 = 0x50;
/// 字母 Q 键。
pub const VK_Q: u16 = 0x51;
/// 字母 R 键。
pub const VK_R: u16 = 0x52;
/// 字母 S 键。
pub const VK_S: u16 = 0x53;
/// 字母 T 键。
pub const VK_T: u16 = 0x54;
/// 字母 U 键。
pub const VK_U: u16 = 0x55;
/// 字母 V 键。
pub const VK_V: u16 = 0x56;
/// 字母 W 键。
pub const VK_W: u16 = 0x57;
/// 字母 X 键。
pub const VK_X: u16 = 0x58;
/// 字母 Y 键。
pub const VK_Y: u16 = 0x59;
/// 字母 Z 键。
pub const VK_Z: u16 = 0x5A;
/// 主键盘区数字 0 键。
pub const VK_DIGIT_0: u16 = 0x30;
/// 主键盘区数字 1 键。
pub const VK_DIGIT_1: u16 = 0x31;
/// 主键盘区数字 2 键。
pub const VK_DIGIT_2: u16 = 0x32;
/// 主键盘区数字 3 键。
pub const VK_DIGIT_3: u16 = 0x33;
/// 主键盘区数字 4 键。
pub const VK_DIGIT_4: u16 = 0x34;
/// 主键盘区数字 5 键。
pub const VK_DIGIT_5: u16 = 0x35;
/// 主键盘区数字 6 键。
pub const VK_DIGIT_6: u16 = 0x36;
/// 主键盘区数字 7 键。
pub const VK_DIGIT_7: u16 = 0x37;
/// 主键盘区数字 8 键。
pub const VK_DIGIT_8: u16 = 0x38;
/// 主键盘区数字 9 键。
pub const VK_DIGIT_9: u16 = 0x39;
/// 功能键 F1。
pub const VK_F1: u16 = 0x70;
/// 功能键 F2。
pub const VK_F2: u16 = 0x71;
/// 功能键 F3。
pub const VK_F3: u16 = 0x72;
/// 功能键 F4。
pub const VK_F4: u16 = 0x73;
/// 功能键 F5。
pub const VK_F5: u16 = 0x74;
/// 功能键 F6。
pub const VK_F6: u16 = 0x75;
/// 功能键 F7。
pub const VK_F7: u16 = 0x76;
/// 功能键 F8。
pub const VK_F8: u16 = 0x77;
/// 功能键 F9。
pub const VK_F9: u16 = 0x78;
/// 功能键 F10。
pub const VK_F10: u16 = 0x79;
/// 功能键 F11。
pub const VK_F11: u16 = 0x7A;
/// 功能键 F12。
pub const VK_F12: u16 = 0x7B;
/// 方向键：左。
pub const VK_ARROW_LEFT: u16 = 0x25;
/// 方向键：上。
pub const VK_ARROW_UP: u16 = 0x26;
/// 方向键：右。
pub const VK_ARROW_RIGHT: u16 = 0x27;
/// 方向键：下。
pub const VK_ARROW_DOWN: u16 = 0x28;
/// 通用 Shift 修饰键（不分左右）。
pub const VK_SHIFT: u16 = 0x10;
/// 通用 Ctrl 修饰键（不分左右）。
pub const VK_CONTROL: u16 = 0x11;
/// 通用 Alt 修饰键（不分左右）。
pub const VK_ALT: u16 = 0x12;
/// 左 Shift。
pub const VK_LSHIFT: u16 = 0xA0;
/// 右 Shift。
pub const VK_RSHIFT: u16 = 0xA1;
/// 左 Ctrl。
pub const VK_LCONTROL: u16 = 0xA2;
/// 右 Ctrl。
pub const VK_RCONTROL: u16 = 0xA3;
/// 左 Alt。
pub const VK_LALT: u16 = 0xA4;
/// 右 Alt（AltGr）。
pub const VK_RALT: u16 = 0xA5;
/// 左 Windows 徽标键。
pub const VK_LWIN: u16 = 0x5B;
/// 右 Windows 徽标键。
pub const VK_RWIN: u16 = 0x5C;
/// 退格键。
pub const VK_BACK: u16 = 0x08;
/// Tab 键。
pub const VK_TAB: u16 = 0x09;
/// 回车键（主键盘与小键盘共用）。
pub const VK_RETURN: u16 = 0x0D;
/// Esc 键。
pub const VK_ESCAPE: u16 = 0x1B;
/// 空格键。
pub const VK_SPACE: u16 = 0x20;
/// Page Up 键。
pub const VK_PRIOR: u16 = 0x21;
/// Page Down 键。
pub const VK_NEXT: u16 = 0x22;
/// End 键。
pub const VK_END: u16 = 0x23;
/// Home 键。
pub const VK_HOME: u16 = 0x24;
/// Insert 键。
pub const VK_INSERT: u16 = 0x2D;
/// Delete 键。
pub const VK_DELETE: u16 = 0x2E;
/// 大写锁定键。
pub const VK_CAPITAL: u16 = 0x14;
/// 数字锁定键。
pub const VK_NUMLOCK: u16 = 0x90;
/// 滚动锁定键。
pub const VK_SCROLL: u16 = 0x91;
/// Print Screen 键。
pub const VK_SNAPSHOT: u16 = 0x2C;
/// Pause / Break 键。
pub const VK_PAUSE: u16 = 0x13;
/// 菜单键（右键菜单）。
pub const VK_APPS: u16 = 0x5D;

/// 协议支持的一个逻辑键。
///
/// 变体顺序固定为：字母 → 数字 → 功能键 → 方向键 → 修饰键 → 编辑键 → 锁定/功能键，
/// 这样 [`VkKey::ALL`] 的顺序稳定，便于测试和调试输出。
/// 未列出的按键（例如厂商自定义键）仍可按原始 VK 码走 [`InputEvent::Key`]，
/// 只是没有稳定的逻辑键名。
///
/// [`InputEvent::Key`]: crate::input::codec::InputEvent::Key
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VkKey {
    /// 字母 A 键。
    A,
    /// 字母 B 键。
    B,
    /// 字母 C 键。
    C,
    /// 字母 D 键。
    D,
    /// 字母 E 键。
    E,
    /// 字母 F 键。
    F,
    /// 字母 G 键。
    G,
    /// 字母 H 键。
    H,
    /// 字母 I 键。
    I,
    /// 字母 J 键。
    J,
    /// 字母 K 键。
    K,
    /// 字母 L 键。
    L,
    /// 字母 M 键。
    M,
    /// 字母 N 键。
    N,
    /// 字母 O 键。
    O,
    /// 字母 P 键。
    P,
    /// 字母 Q 键。
    Q,
    /// 字母 R 键。
    R,
    /// 字母 S 键。
    S,
    /// 字母 T 键。
    T,
    /// 字母 U 键。
    U,
    /// 字母 V 键。
    V,
    /// 字母 W 键。
    W,
    /// 字母 X 键。
    X,
    /// 字母 Y 键。
    Y,
    /// 字母 Z 键。
    Z,
    /// 主键盘区数字 0 键。
    Digit0,
    /// 主键盘区数字 1 键。
    Digit1,
    /// 主键盘区数字 2 键。
    Digit2,
    /// 主键盘区数字 3 键。
    Digit3,
    /// 主键盘区数字 4 键。
    Digit4,
    /// 主键盘区数字 5 键。
    Digit5,
    /// 主键盘区数字 6 键。
    Digit6,
    /// 主键盘区数字 7 键。
    Digit7,
    /// 主键盘区数字 8 键。
    Digit8,
    /// 主键盘区数字 9 键。
    Digit9,
    /// 功能键 F1。
    F1,
    /// 功能键 F2。
    F2,
    /// 功能键 F3。
    F3,
    /// 功能键 F4。
    F4,
    /// 功能键 F5。
    F5,
    /// 功能键 F6。
    F6,
    /// 功能键 F7。
    F7,
    /// 功能键 F8。
    F8,
    /// 功能键 F9。
    F9,
    /// 功能键 F10。
    F10,
    /// 功能键 F11。
    F11,
    /// 功能键 F12。
    F12,
    /// 方向键：左。
    ArrowLeft,
    /// 方向键：上。
    ArrowUp,
    /// 方向键：右。
    ArrowRight,
    /// 方向键：下。
    ArrowDown,
    /// 通用 Shift 修饰键（不分左右）。
    Shift,
    /// 通用 Ctrl 修饰键（不分左右）。
    Control,
    /// 通用 Alt 修饰键（不分左右）。
    Alt,
    /// 左 Shift。
    LeftShift,
    /// 右 Shift。
    RightShift,
    /// 左 Ctrl。
    LeftControl,
    /// 右 Ctrl。
    RightControl,
    /// 左 Alt。
    LeftAlt,
    /// 右 Alt（AltGr）。
    RightAlt,
    /// 左 Windows 徽标键。
    LeftWindows,
    /// 右 Windows 徽标键。
    RightWindows,
    /// 退格键。
    Backspace,
    /// Tab 键。
    Tab,
    /// 回车键（主键盘与小键盘共用）。
    Enter,
    /// Esc 键。
    Escape,
    /// 空格键。
    Space,
    /// Page Up 键。
    PageUp,
    /// Page Down 键。
    PageDown,
    /// End 键。
    End,
    /// Home 键。
    Home,
    /// Insert 键。
    Insert,
    /// Delete 键。
    Delete,
    /// 大写锁定键。
    CapsLock,
    /// 数字锁定键。
    NumLock,
    /// 滚动锁定键。
    ScrollLock,
    /// Print Screen 键。
    PrintScreen,
    /// Pause / Break 键。
    Pause,
    /// 菜单键（右键菜单）。
    ContextMenu,
}

impl VkKey {
    /// 全部支持逻辑键的稳定顺序表。
    pub const ALL: &'static [Self] = &[
        Self::A,
        Self::B,
        Self::C,
        Self::D,
        Self::E,
        Self::F,
        Self::G,
        Self::H,
        Self::I,
        Self::J,
        Self::K,
        Self::L,
        Self::M,
        Self::N,
        Self::O,
        Self::P,
        Self::Q,
        Self::R,
        Self::S,
        Self::T,
        Self::U,
        Self::V,
        Self::W,
        Self::X,
        Self::Y,
        Self::Z,
        Self::Digit0,
        Self::Digit1,
        Self::Digit2,
        Self::Digit3,
        Self::Digit4,
        Self::Digit5,
        Self::Digit6,
        Self::Digit7,
        Self::Digit8,
        Self::Digit9,
        Self::F1,
        Self::F2,
        Self::F3,
        Self::F4,
        Self::F5,
        Self::F6,
        Self::F7,
        Self::F8,
        Self::F9,
        Self::F10,
        Self::F11,
        Self::F12,
        Self::ArrowLeft,
        Self::ArrowUp,
        Self::ArrowRight,
        Self::ArrowDown,
        Self::Shift,
        Self::Control,
        Self::Alt,
        Self::LeftShift,
        Self::RightShift,
        Self::LeftControl,
        Self::RightControl,
        Self::LeftAlt,
        Self::RightAlt,
        Self::LeftWindows,
        Self::RightWindows,
        Self::Backspace,
        Self::Tab,
        Self::Enter,
        Self::Escape,
        Self::Space,
        Self::PageUp,
        Self::PageDown,
        Self::End,
        Self::Home,
        Self::Insert,
        Self::Delete,
        Self::CapsLock,
        Self::NumLock,
        Self::ScrollLock,
        Self::PrintScreen,
        Self::Pause,
        Self::ContextMenu,
    ];

    /// 返回该逻辑键对应的 Windows 虚拟键码。
    pub const fn as_vk(self) -> u16 {
        match self {
            Self::A => VK_A,
            Self::B => VK_B,
            Self::C => VK_C,
            Self::D => VK_D,
            Self::E => VK_E,
            Self::F => VK_F,
            Self::G => VK_G,
            Self::H => VK_H,
            Self::I => VK_I,
            Self::J => VK_J,
            Self::K => VK_K,
            Self::L => VK_L,
            Self::M => VK_M,
            Self::N => VK_N,
            Self::O => VK_O,
            Self::P => VK_P,
            Self::Q => VK_Q,
            Self::R => VK_R,
            Self::S => VK_S,
            Self::T => VK_T,
            Self::U => VK_U,
            Self::V => VK_V,
            Self::W => VK_W,
            Self::X => VK_X,
            Self::Y => VK_Y,
            Self::Z => VK_Z,
            Self::Digit0 => VK_DIGIT_0,
            Self::Digit1 => VK_DIGIT_1,
            Self::Digit2 => VK_DIGIT_2,
            Self::Digit3 => VK_DIGIT_3,
            Self::Digit4 => VK_DIGIT_4,
            Self::Digit5 => VK_DIGIT_5,
            Self::Digit6 => VK_DIGIT_6,
            Self::Digit7 => VK_DIGIT_7,
            Self::Digit8 => VK_DIGIT_8,
            Self::Digit9 => VK_DIGIT_9,
            Self::F1 => VK_F1,
            Self::F2 => VK_F2,
            Self::F3 => VK_F3,
            Self::F4 => VK_F4,
            Self::F5 => VK_F5,
            Self::F6 => VK_F6,
            Self::F7 => VK_F7,
            Self::F8 => VK_F8,
            Self::F9 => VK_F9,
            Self::F10 => VK_F10,
            Self::F11 => VK_F11,
            Self::F12 => VK_F12,
            Self::ArrowLeft => VK_ARROW_LEFT,
            Self::ArrowUp => VK_ARROW_UP,
            Self::ArrowRight => VK_ARROW_RIGHT,
            Self::ArrowDown => VK_ARROW_DOWN,
            Self::Shift => VK_SHIFT,
            Self::Control => VK_CONTROL,
            Self::Alt => VK_ALT,
            Self::LeftShift => VK_LSHIFT,
            Self::RightShift => VK_RSHIFT,
            Self::LeftControl => VK_LCONTROL,
            Self::RightControl => VK_RCONTROL,
            Self::LeftAlt => VK_LALT,
            Self::RightAlt => VK_RALT,
            Self::LeftWindows => VK_LWIN,
            Self::RightWindows => VK_RWIN,
            Self::Backspace => VK_BACK,
            Self::Tab => VK_TAB,
            Self::Enter => VK_RETURN,
            Self::Escape => VK_ESCAPE,
            Self::Space => VK_SPACE,
            Self::PageUp => VK_PRIOR,
            Self::PageDown => VK_NEXT,
            Self::End => VK_END,
            Self::Home => VK_HOME,
            Self::Insert => VK_INSERT,
            Self::Delete => VK_DELETE,
            Self::CapsLock => VK_CAPITAL,
            Self::NumLock => VK_NUMLOCK,
            Self::ScrollLock => VK_SCROLL,
            Self::PrintScreen => VK_SNAPSHOT,
            Self::Pause => VK_PAUSE,
            Self::ContextMenu => VK_APPS,
        }
    }

    /// 从 Windows 虚拟键码还原逻辑键；未收录的码返回 `None`。
    ///
    /// 返回 `Option` 而不是兜底变体：调用方需要区分「已知逻辑键」与
    /// 「只带原始 VK 的未知键」，后者仍可原样编码注入。
    pub fn from_vk(vk: u16) -> Option<Self> {
        if vk == 0 {
            return None;
        }
        Self::ALL.iter().copied().find(|key| key.as_vk() == vk)
    }

    /// 返回稳定的逻辑键名（用于前端按键配置、日志与测试断言）。
    pub const fn logical_name(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
            Self::G => "G",
            Self::H => "H",
            Self::I => "I",
            Self::J => "J",
            Self::K => "K",
            Self::L => "L",
            Self::M => "M",
            Self::N => "N",
            Self::O => "O",
            Self::P => "P",
            Self::Q => "Q",
            Self::R => "R",
            Self::S => "S",
            Self::T => "T",
            Self::U => "U",
            Self::V => "V",
            Self::W => "W",
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
            Self::Digit0 => "0",
            Self::Digit1 => "1",
            Self::Digit2 => "2",
            Self::Digit3 => "3",
            Self::Digit4 => "4",
            Self::Digit5 => "5",
            Self::Digit6 => "6",
            Self::Digit7 => "7",
            Self::Digit8 => "8",
            Self::Digit9 => "9",
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
            Self::ArrowLeft => "ArrowLeft",
            Self::ArrowUp => "ArrowUp",
            Self::ArrowRight => "ArrowRight",
            Self::ArrowDown => "ArrowDown",
            Self::Shift => "Shift",
            Self::Control => "Control",
            Self::Alt => "Alt",
            Self::LeftShift => "LeftShift",
            Self::RightShift => "RightShift",
            Self::LeftControl => "LeftControl",
            Self::RightControl => "RightControl",
            Self::LeftAlt => "LeftAlt",
            Self::RightAlt => "RightAlt",
            Self::LeftWindows => "LeftWindows",
            Self::RightWindows => "RightWindows",
            Self::Backspace => "Backspace",
            Self::Tab => "Tab",
            Self::Enter => "Enter",
            Self::Escape => "Escape",
            Self::Space => "Space",
            Self::PageUp => "PageUp",
            Self::PageDown => "PageDown",
            Self::End => "End",
            Self::Home => "Home",
            Self::Insert => "Insert",
            Self::Delete => "Delete",
            Self::CapsLock => "CapsLock",
            Self::NumLock => "NumLock",
            Self::ScrollLock => "ScrollLock",
            Self::PrintScreen => "PrintScreen",
            Self::Pause => "Pause",
            Self::ContextMenu => "ContextMenu",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// 逻辑键与 VK 必须一一对应：每个键都能从自己的 VK 还原。
    #[test]
    fn every_logical_key_round_trips() {
        for key in VkKey::ALL {
            assert_eq!(VkKey::from_vk(key.as_vk()), Some(*key), "{}", key.logical_name());
        }
    }

    /// VK 码不允许重复，否则 `from_vk` 会静默拿到错误的键。
    #[test]
    fn every_vk_code_is_unique() {
        let codes: BTreeSet<u16> = VkKey::ALL.iter().map(|key| key.as_vk()).collect();
        assert_eq!(codes.len(), VkKey::ALL.len());
    }

    /// 逻辑键名不允许重复，前端配置依赖它作为稳定标识。
    #[test]
    fn every_logical_name_is_unique() {
        let names: BTreeSet<&'static str> =
            VkKey::ALL.iter().map(|key| key.logical_name()).collect();
        assert_eq!(names.len(), VkKey::ALL.len());
    }

    /// 锁定若干常见键的原始数值，防止有人误改常量。
    #[test]
    fn known_vk_values_are_stable() {
        assert_eq!(VkKey::A.as_vk(), 0x41);
        assert_eq!(VkKey::Z.as_vk(), 0x5A);
        assert_eq!(VkKey::Digit0.as_vk(), 0x30);
        assert_eq!(VkKey::Digit9.as_vk(), 0x39);
        assert_eq!(VkKey::F1.as_vk(), 0x70);
        assert_eq!(VkKey::F12.as_vk(), 0x7B);
        assert_eq!(VkKey::ArrowLeft.as_vk(), 0x25);
        assert_eq!(VkKey::Enter.as_vk(), 0x0D);
        assert_eq!(VkKey::Space.as_vk(), 0x20);
        assert_eq!(VkKey::Delete.as_vk(), 0x2E);
        assert_eq!(VkKey::LeftShift.as_vk(), 0xA0);
        assert_eq!(VkKey::RightWindows.as_vk(), 0x5C);
    }

    /// `from_vk` 对 0 和未收录的码返回 `None`，不做兜底。
    #[test]
    fn unknown_vk_returns_none() {
        assert_eq!(VkKey::from_vk(0), None);
        assert_eq!(VkKey::from_vk(0x7C), None);
        assert_eq!(VkKey::from_vk(0xFFFE), None);
    }

    /// 常见逻辑键名与前端约定一致。
    #[test]
    fn logical_names_match_contract() {
        assert_eq!(VkKey::A.logical_name(), "A");
        assert_eq!(VkKey::Digit7.logical_name(), "7");
        assert_eq!(VkKey::F12.logical_name(), "F12");
        assert_eq!(VkKey::ArrowDown.logical_name(), "ArrowDown");
        assert_eq!(VkKey::RightControl.logical_name(), "RightControl");
        assert_eq!(VkKey::PageUp.logical_name(), "PageUp");
    }
}
