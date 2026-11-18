//! `input_text::keysym` 的单元测试：只验证纯映射表，不碰 X11。

use super::*;

/// 每个逻辑键都必须有非空、无空白的 X11 键名，否则 `XStringToKeysym` 会失败。
#[test]
fn keysym_names_are_single_tokens() {
    for key in VkKey::ALL {
        let name = keysym_name(*key);
        assert!(!name.is_empty(), "键 {key:?} 的 X11 名称为空");
        assert!(!name.chars().any(|c| c.is_whitespace()), "键 {key:?} 的 X11 名称含空白: {name:?}");
    }
}

/// 抽查与直觉拼写不同的键名，防止有人用 `logical_name` 偷懒替换。
#[test]
fn named_keys_follow_x11_spelling() {
    assert_eq!(keysym_name(VkKey::Enter), "Return");
    assert_eq!(keysym_name(VkKey::Backspace), "BackSpace");
    assert_eq!(keysym_name(VkKey::Space), "space");
    assert_eq!(keysym_name(VkKey::ArrowLeft), "Left");
    assert_eq!(keysym_name(VkKey::PageUp), "Prior");
    assert_eq!(keysym_name(VkKey::LeftWindows), "Super_L");
    assert_eq!(keysym_name(VkKey::ContextMenu), "Menu");
    assert_eq!(keysym_name(VkKey::PrintScreen), "Print");
}

/// 字母键统一输出小写：上层用 Shift 事件控制大小写，键名不得自带大写。
#[test]
fn letter_keys_are_lowercase() {
    assert_eq!(keysym_name(VkKey::A), "a");
    assert_eq!(keysym_name(VkKey::Z), "z");
}
