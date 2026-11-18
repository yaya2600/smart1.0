//! `input_text` 的单元测试：只验证纯函数部分的字符判定，不碰 X11。

use super::*;

/// ASCII 可打印区间的判定边界：空格与波浪号在内，控制字符与中文在外。
#[test]
fn ascii_printable_range_is_inclusive() {
    assert!(is_ascii_printable(' '));
    assert!(is_ascii_printable('~'));
    assert!(!is_ascii_printable('\u{1F}'));
    assert!(!is_ascii_printable('\u{7F}'));
    assert!(!is_ascii_printable('中'));
}

/// 文本专用分支的常量必须与协议约定一致：`\r` 丢弃、`\n` 回车、`\t` 制表。
#[test]
fn text_control_constants_match_protocol() {
    assert_eq!(CHAR_CARRIAGE_RETURN, '\r');
    assert_eq!(CHAR_LINE_FEED, '\n');
    assert_eq!(CHAR_TAB, '\t');
    assert_eq!(XK_NAME_RETURN, "Return");
    assert_eq!(XK_NAME_TAB, "Tab");
    assert_eq!(CHAR_SPACE, ' ');
    assert_eq!(XK_NAME_SPACE, "space");
}
