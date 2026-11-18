//! 逻辑键 → X11 keysym 名的映射表。
//!
//! 出处：X11 `X11/keysymdef.h`。键盘事件（`InputEvent::Key`）与文本注入最终都要
//! 落到一个 keysym 上，再由 XTest 按「键码」注入，所以这张表是两条路径的共用底座。
//!
//! 单独成文件的原因：80 个键的映射表约 90 行，留在 `input_text.rs` 会把那个文件
//! 顶过 300 非空行上限，也不利于把「表」和「注入流程」分开阅读。

use red_cell_common::input::VkKey;

/// 返回逻辑键对应的 X11 keysym 名。
///
/// 注意几处与直觉不同的拼写：`BackSpace`（大写 S）、`Prior` / `Next`
/// （PageUp / PageDown）、`space`（全小写）、方向键 `Left` / `Up` / `Right` /
/// `Down`、`Super_L` / `Super_R`（Windows 键）、`Print`（PrintScreen）。
///
/// 字母统一输出小写：Shift 由协议事件单独下发，键名里再编码大写会导致
/// 「Shift 按下 + 字母按下」被目标端解释成两次大写切换。
pub(crate) fn keysym_name(key: VkKey) -> &'static str {
    match key {
        // 26 个字母统一小写：大写由 Shift 事件表达，键名不承担大小写语义。
        VkKey::A => "a",
        VkKey::B => "b",
        VkKey::C => "c",
        VkKey::D => "d",
        VkKey::E => "e",
        VkKey::F => "f",
        VkKey::G => "g",
        VkKey::H => "h",
        VkKey::I => "i",
        VkKey::J => "j",
        VkKey::K => "k",
        VkKey::L => "l",
        VkKey::M => "m",
        VkKey::N => "n",
        VkKey::O => "o",
        VkKey::P => "p",
        VkKey::Q => "q",
        VkKey::R => "r",
        VkKey::S => "s",
        VkKey::T => "t",
        VkKey::U => "u",
        VkKey::V => "v",
        VkKey::W => "w",
        VkKey::X => "x",
        VkKey::Y => "y",
        VkKey::Z => "z",
        // 主键盘数字：键名就是数字字符本身，不带 "KP_" 前缀（那是小键盘）。
        VkKey::Digit0 => "0",
        VkKey::Digit1 => "1",
        VkKey::Digit2 => "2",
        VkKey::Digit3 => "3",
        VkKey::Digit4 => "4",
        VkKey::Digit5 => "5",
        VkKey::Digit6 => "6",
        VkKey::Digit7 => "7",
        VkKey::Digit8 => "8",
        VkKey::Digit9 => "9",
        // 功能键：X11 里就叫 F1..F12，大小写敏感。
        VkKey::F1 => "F1",
        VkKey::F2 => "F2",
        VkKey::F3 => "F3",
        VkKey::F4 => "F4",
        VkKey::F5 => "F5",
        VkKey::F6 => "F6",
        VkKey::F7 => "F7",
        VkKey::F8 => "F8",
        VkKey::F9 => "F9",
        VkKey::F10 => "F10",
        VkKey::F11 => "F11",
        VkKey::F12 => "F12",
        // 方向键：X11 用 Left/Up/Right/Down，没有 "Arrow" 前缀。
        VkKey::ArrowLeft => "Left",
        VkKey::ArrowUp => "Up",
        VkKey::ArrowRight => "Right",
        VkKey::ArrowDown => "Down",
        // 泛修饰键（协议不区分左右）统一落到左键；前端要按右键时下发 Left/Right 变体。
        VkKey::Shift => "Shift_L",
        VkKey::Control => "Control_L",
        VkKey::Alt => "Alt_L",
        VkKey::LeftShift => "Shift_L",
        VkKey::RightShift => "Shift_R",
        VkKey::LeftControl => "Control_L",
        VkKey::RightControl => "Control_R",
        VkKey::LeftAlt => "Alt_L",
        VkKey::RightAlt => "Alt_R",
        // Windows 键在 X11 里是 Super 修饰键；左右各一个。
        VkKey::LeftWindows => "Super_L",
        VkKey::RightWindows => "Super_R",
        // 编辑键区：注意 BackSpace 的大写 S，以及 Prior/Next 这两个老式拼写。
        VkKey::Backspace => "BackSpace",
        VkKey::Tab => "Tab",
        VkKey::Enter => "Return",
        VkKey::Escape => "Escape",
        VkKey::Space => "space",
        VkKey::PageUp => "Prior",
        VkKey::PageDown => "Next",
        VkKey::End => "End",
        VkKey::Home => "Home",
        VkKey::Insert => "Insert",
        VkKey::Delete => "Delete",
        // 锁定键：X11 名用下划线分隔，与协议里的 CamelCase 不同。
        VkKey::CapsLock => "Caps_Lock",
        VkKey::NumLock => "Num_Lock",
        VkKey::ScrollLock => "Scroll_Lock",
        // 打印 / 暂停 / 菜单：Print 截屏键在 X11 里叫 Print，不是 PrintScreen。
        VkKey::PrintScreen => "Print",
        VkKey::Pause => "Pause",
        VkKey::ContextMenu => "Menu",
    }
}

#[cfg(test)]
mod tests;
