use super::*;

/// 构造 8 字节卸载载荷：`[flags][delay]`，均为小端 u32。
fn payload(flags: u32, delay_seconds: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8);
    bytes.extend_from_slice(&flags.to_le_bytes());
    bytes.extend_from_slice(&delay_seconds.to_le_bytes());
    bytes
}

#[test]
fn empty_payload_uses_default_options() {
    let options = parse_uninstall_options(&[]);
    assert_eq!(options.flags, DEFAULT_UNINSTALL_FLAGS);
    assert_eq!(options.delay_seconds, DEFAULT_DELETE_DELAY_SECONDS);
}

#[test]
fn parses_flags_and_delay() {
    let options = parse_uninstall_options(&payload(2, 10));
    assert_eq!(options.flags, 2);
    assert_eq!(options.delay_seconds, 10);
}

#[test]
fn clamps_delay_to_protocol_maximum() {
    let options = parse_uninstall_options(&payload(1, MAX_DELETE_DELAY_SECONDS + 100));
    assert_eq!(options.delay_seconds, MAX_DELETE_DELAY_SECONDS);
}

#[test]
fn truncated_delay_falls_back_without_losing_flags() {
    let options = parse_uninstall_options(&2u32.to_le_bytes());
    assert_eq!(options.flags, 2);
    assert_eq!(options.delay_seconds, DEFAULT_DELETE_DELAY_SECONDS);
}

#[test]
fn default_mask_enables_all_three_steps() {
    assert_eq!(DEFAULT_UNINSTALL_FLAGS & 1, 1, "应包含清持久化");
    assert_eq!(DEFAULT_UNINSTALL_FLAGS & 2, 2, "应包含删自身");
    assert_eq!(DEFAULT_UNINSTALL_FLAGS & 4, 4, "应包含回包后退出");
}
